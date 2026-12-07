use crate::{Error, ObjectResult, Progress, Result, TaskReport, TaskState, TaskStatus};
use dim_agent_capabilities::file_storage::{
    Bytes, FileStorage, PathRequest, Permissions, ReadRequest, RootRef, WriteRequest,
};
use rutis::{Ctx, host::CtxHost};
use serde::de::DeserializeOwned;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Ledger {
    pub files: Arc<FileStorage>,
    home: PathBuf,
    progress: watch::Sender<Option<Progress>>,
}

/// Holds the system file lock for one migration run. The lock is released
/// when the file closes, including when the process exits.
pub(crate) struct RunGuard {
    _file: File,
}

pub(crate) async fn acquire_run(path: String) -> Result<RunGuard> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| Error::Source(format!("Migration run lock cannot be opened: {error}")))?;
    match file.try_lock() {
        Ok(()) => Ok(RunGuard { _file: file }),
        Err(TryLockError::WouldBlock) => Err(Error::Object(
            "Another migration run holds this task".into(),
        )),
        Err(TryLockError::Error(error)) => Err(Error::Source(format!(
            "Migration run lock cannot be acquired: {error}"
        ))),
    }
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
                &Ctx::root().unwrap(),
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
        acquire_run(path).await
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
        let path = self.at(self.relative(id, "run")?);
        let Ok(file) = File::options().read(true).write(true).open(path) else {
            return Ok(false);
        };
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(Error::Source(format!(
                "Migration run lock cannot be inspected: {error}"
            ))),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_second_run_lock_is_refused_until_the_first_guard_drops() {
        let directory = std::env::temp_dir().join(format!("dim-run-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("run").to_string_lossy().into_owned();
        let first = acquire_run(path.clone()).await.unwrap();
        assert!(acquire_run(path.clone()).await.is_err());
        drop(first);
        let second = acquire_run(path).await.unwrap();
        drop(second);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
