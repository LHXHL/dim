use crate::{Error, ObjectResult, Progress, Result, TaskReport, TaskState, TaskStatus};
use dim_agent_capabilities::file_storage::{
    Bytes, FileError, FileStorage, PathRequest, Permissions, ReadRequest, RemoveTarget, RootRef,
    UpdateRequest, WriteRequest,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Ledger {
    pub files: Arc<FileStorage>,
    home: PathBuf,
    progress: watch::Sender<Option<Progress>>,
}

/// One snapshot-run declaration: the process that owns the run and when it
/// declared it. A declaration whose process is gone is reclaimed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunDeclaration {
    pid: u32,
    started_at: u64,
    nonce: String,
}

/// Holds a run declaration for the duration of one migration task. Dropping
/// it removes the declaration; a process that dies leaves it for the next
/// run to reclaim.
pub(crate) struct RunGuard {
    files: Arc<FileStorage>,
    path: String,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let files = self.files.clone();
        let path = self.path.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = files.remove(RemoveTarget::Path { path }).await;
            });
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn process_alive(pid: u32) -> bool {
    pid == std::process::id() || Path::new("/proc").join(pid.to_string()).exists()
}

pub(crate) async fn acquire_run(files: &Arc<FileStorage>, path: String) -> Result<RunGuard> {
    let declaration = RunDeclaration {
        pid: std::process::id(),
        started_at: now_millis(),
        nonce: uuid::Uuid::new_v4().to_string(),
    };
    let bytes = serde_json::to_vec(&declaration)
        .map_err(|_| Error::Source("Migration run declaration cannot be encoded".into()))?;
    let bytes = Arc::new(std::sync::Mutex::new(Some(bytes)));
    files
        .update(
            UpdateRequest {
                path: path.clone(),
                claim_id: None,
            },
            move |current| {
                let bytes = bytes.clone();
                let declaration = declaration.clone();
                Box::pin(async move {
                    if let Some(current) = current {
                        let current = current
                            .decode()
                            .map_err(|error| FileError::rejected("invalid", error.to_string()))?;
                        if serde_json::from_slice::<RunDeclaration>(&current).is_ok_and(
                            |previous| {
                                process_alive(previous.pid) && previous.pid != declaration.pid
                            },
                        ) {
                            return Err(FileError::rejected(
                                "locked",
                                "another migration run holds the task",
                            ));
                        }
                    }
                    Ok(bytes.lock().unwrap().take().map(Bytes::new))
                })
            },
        )
        .await
        .map_err(|error| match error {
            FileError::Rejected { reason, .. } if reason == "locked" => {
                Error::Object("Another migration run holds this task".into())
            }
            error => error.into(),
        })?;
    Ok(RunGuard {
        files: files.clone(),
        path,
    })
}

impl Ledger {
    pub async fn open(
        files: Arc<FileStorage>,
        progress: watch::Sender<Option<Progress>>,
    ) -> Result<Self> {
        let home = PathBuf::from(files.root_path(RootRef { root: 0 }).await?.path);
        let ledger = Self {
            files,
            home,
            progress,
        };
        for path in ["migration", "migration/tasks", "migration/snapshots"] {
            ledger.create_directory(path).await?;
        }
        Ok(ledger)
    }

    fn relative(&self, id: &str, name: &str) -> Result<PathBuf> {
        uuid::Uuid::parse_str(id).map_err(|_| Error::Object("Task id must be a UUID".into()))?;
        Ok(PathBuf::from("migration/tasks").join(id).join(name))
    }

    fn at(&self, relative: impl AsRef<Path>) -> String {
        self.home.join(relative).to_string_lossy().into_owned()
    }

    async fn create_directory(&self, relative: impl AsRef<Path>) -> Result<()> {
        self.files
            .create_directory(PathRequest {
                path: self.at(relative),
            })
            .await?;
        Ok(())
    }

    async fn write(&self, relative: impl AsRef<Path>, bytes: Vec<u8>) -> Result<()> {
        let bytes = Arc::new(std::sync::Mutex::new(Some(bytes)));
        self.files
            .write(
                WriteRequest {
                    path: self.at(relative),
                    permissions: Permissions::Preserve,
                },
                move || {
                    let bytes = bytes.clone();
                    Box::pin(async move { Ok(bytes.lock().unwrap().take().map(Bytes::new)) })
                },
            )
            .await?;
        Ok(())
    }

    async fn read_bytes(&self, relative: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
        let reply = self
            .files
            .read(ReadRequest {
                path: self.at(relative),
                offset: None,
                length: None,
            })
            .await?;
        match reply.data {
            None => Ok(None),
            Some(data) => Ok(Some(
                data.decode()
                    .map_err(|error| Error::Source(error.to_string()))?,
            )),
        }
    }

    pub async fn create(&self, id: &str) -> Result<()> {
        self.relative(id, "state.json")?;
        self.create_directory(PathBuf::from("migration/tasks").join(id))
            .await?;
        self.create_directory(self.relative(id, "results")?).await?;
        Ok(())
    }

    /// Declares this process as the run's owner. A declaration of a live
    /// process refuses a second run; a dead one is reclaimed.
    pub async fn lock(&self, id: &str) -> Result<RunGuard> {
        let path = self.at(self.relative(id, "run")?);
        acquire_run(&self.files, path).await
    }

    pub async fn save(&self, task: &TaskState) -> Result<()> {
        let bytes = serde_json::to_vec(task)
            .map_err(|_| Error::Source("Task state cannot be encoded".into()))?;
        self.write(self.relative(&task.id, "state.json")?, bytes)
            .await
    }

    async fn read<T: DeserializeOwned>(&self, relative: impl AsRef<Path>) -> Result<T> {
        let bytes = self
            .read_bytes(relative)
            .await?
            .ok_or_else(|| Error::Source("Migration record is missing".into()))?;
        serde_json::from_slice(&bytes).map_err(|_| {
            Error::Source("Migration record has an unsupported or damaged format".into())
        })
    }

    async fn state_opt(&self, id: &str) -> Result<Option<TaskState>> {
        let relative = self.relative(id, "state.json")?;
        let Some(bytes) = self.read_bytes(&relative).await? else {
            return Ok(None);
        };
        let mut task: TaskState = serde_json::from_slice(&bytes).map_err(|_| {
            Error::Source("Migration record has an unsupported or damaged format".into())
        })?;
        if task.format != 1 || task.id != id {
            return Err(Error::Source(
                "Migration task identity or format does not match".into(),
            ));
        }
        if task.status == TaskStatus::Running && !self.run_is_live(id).await? {
            task.status = TaskStatus::Interrupted;
        }
        Ok(Some(task))
    }

    async fn run_is_live(&self, id: &str) -> Result<bool> {
        let Some(bytes) = self.read_bytes(self.relative(id, "run")?).await? else {
            return Ok(false);
        };
        let Ok(declaration) = serde_json::from_slice::<RunDeclaration>(&bytes) else {
            return Ok(false);
        };
        Ok(process_alive(declaration.pid))
    }

    pub async fn state(&self, id: &str) -> Result<TaskState> {
        self.state_opt(id)
            .await?
            .ok_or_else(|| Error::Source("Migration task state is missing".into()))
    }

    pub async fn object(&self, id: &str, result: &ObjectResult) -> Result<()> {
        let digest = crate::source::fingerprint(&(result.kind.as_str(), result.id.as_str()))?;
        let bytes = serde_json::to_vec(result)
            .map_err(|_| Error::Source("Object result cannot be encoded".into()))?;
        self.write(self.relative(id, &format!("results/{digest}.json"))?, bytes)
            .await?;
        self.progress.send_modify(|progress| {
            if let Some(progress) = progress
                && progress.task.id == id
            {
                progress.recent.push_back(result.clone());
                if progress.recent.len() > 8 {
                    progress.recent.pop_front();
                }
            }
        });
        Ok(())
    }

    pub async fn report(&self, id: &str) -> Result<TaskReport> {
        let task = self.state(id).await?;
        let directory = PathBuf::from("migration/tasks").join(id).join("results");
        let listing = self
            .files
            .list(PathRequest {
                path: self.at(&directory),
            })
            .await?;
        let mut objects = Vec::new();
        for entry in listing.entries {
            let name = entry
                .name
                .to_str()
                .ok_or_else(|| Error::Source("Migration result path is not UTF-8".into()))?;
            if !name.ends_with(".json") {
                return Err(Error::Source("Unexpected migration result entry".into()));
            }
            objects.push(self.read(directory.join(name)).await?);
        }
        objects
            .sort_by(|a: &ObjectResult, b: &ObjectResult| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
        Ok(TaskReport { task, objects })
    }

    pub async fn list(&self) -> Result<Vec<TaskState>> {
        let mut tasks = Vec::new();
        let listing = self
            .files
            .list(PathRequest {
                path: self.at("migration/tasks"),
            })
            .await?;
        for entry in listing.entries {
            let id = entry
                .name
                .to_str()
                .ok_or_else(|| Error::Source("Migration task path is not UTF-8".into()))?;
            match self.state_opt(id).await {
                Ok(Some(task)) => tasks.push(task),
                Ok(None) => {
                    let results = self
                        .files
                        .list(PathRequest {
                            path: self
                                .at(PathBuf::from("migration/tasks").join(id).join("results")),
                        })
                        .await;
                    match results {
                        Ok(listing) if listing.entries.is_empty() => {}
                        Ok(_) => {
                            return Err(Error::Source(
                                "Migration task results lack their durable task state".into(),
                            ));
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(tasks)
    }

    pub async fn request_cancel(&self, id: &str) -> Result<()> {
        self.write(self.relative(id, "cancel")?, b"true".to_vec())
            .await
    }

    pub async fn cancelled(&self, id: &str) -> Result<bool> {
        match self.read_bytes(self.relative(id, "cancel")?).await? {
            None => Ok(false),
            Some(value) if value == b"true" => Ok(true),
            Some(_) => Err(Error::Source(
                "Migration cancellation record is invalid".into(),
            )),
        }
    }
}
