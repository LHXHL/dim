use super::{
    SqliteStorage,
    blob::{
        BlobError, BlobKind, BlobPutSource, BlobStore, EXEC_OUTPUT_PREFIX, LocalFsBlobStore,
        SESSION_FILES_PREFIX, valid_blob_key, valid_blob_segment,
    },
    postgres::PostgresStorage,
    sqlite::error,
};
use dim_agent_capabilities::{
    file_storage::{FileError, FileStorage, PAGE_LIMIT, RemoveTarget, RootRef},
    host::{
        BLOB_REF_PREFIX, OutputBlobRange, SessionFileError, SessionFileErrorCode,
        SessionFilesService, StoredSessionFile,
    },
    host_platform::{HostPlatform, HostPlatformError, RemoveOutputDirectoryRequest},
};
use dim_agent_runtime::Result as StoreResult;
use rusqlite::{Connection, TransactionBehavior, params};
use rutis::Ctx;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    future::Future,
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const OUTPUT_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(any(test, feature = "testing"))]
enum ReadGap {
    Unlink(PathBuf),
    WaitForCancellation(tokio::sync::oneshot::Sender<()>),
}

#[cfg(any(test, feature = "testing"))]
static READ_GAPS: Mutex<Vec<(String, ReadGap)>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "testing"))]
pub struct ReadGapGuard {
    file_id: String,
    drop_path: Option<PathBuf>,
}

#[cfg(any(test, feature = "testing"))]
impl ReadGapGuard {
    pub fn unlink(file_id: impl Into<String>, directory: PathBuf) -> Self {
        let file_id = file_id.into();
        READ_GAPS
            .lock()
            .unwrap()
            .push((file_id.clone(), ReadGap::Unlink(directory.clone())));
        Self {
            file_id,
            drop_path: Some(directory),
        }
    }

    pub fn hold_until_cancelled(file_id: &str) -> (Self, tokio::sync::oneshot::Receiver<()>) {
        let (entered, ready) = tokio::sync::oneshot::channel();
        READ_GAPS
            .lock()
            .unwrap()
            .push((file_id.to_owned(), ReadGap::WaitForCancellation(entered)));
        (
            Self {
                file_id: file_id.to_owned(),
                drop_path: None,
            },
            ready,
        )
    }
}

#[cfg(any(test, feature = "testing"))]
impl Drop for ReadGapGuard {
    fn drop(&mut self) {
        READ_GAPS
            .lock()
            .unwrap()
            .retain(|(id, _)| id != &self.file_id);
        if let Some(path) = self.drop_path.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(any(test, feature = "testing"))]
async fn read_gap_fire(file_id: &str, cancel: &CancellationToken) {
    let gap = {
        let mut gaps = READ_GAPS.lock().unwrap();
        let Some(position) = gaps.iter().position(|(id, _)| id == file_id) else {
            return;
        };
        gaps.remove(position).1
    };
    match gap {
        ReadGap::Unlink(path) => {
            let _ = std::fs::remove_dir_all(path);
        }
        ReadGap::WaitForCancellation(entered) => {
            if entered.send(()).is_ok() {
                cancel.cancelled().await;
            }
        }
    }
}

pub(super) struct RemovableOutputs {
    pub(super) local_directories: Vec<PathBuf>,
    pub(super) blob_keys: Vec<String>,
}

#[async_trait::async_trait]
pub(super) trait FileRecords: Send + Sync {
    async fn reserve_file(
        &self,
        session: String,
        id: String,
        generation: String,
    ) -> StoreResult<bool>;
    async fn commit_file(
        &self,
        session: String,
        id: String,
        generation: String,
    ) -> StoreResult<Commit>;
    async fn abandon_file(&self, id: String, generation: String) -> StoreResult<usize>;
    async fn register_output(&self, session: String, path: String) -> StoreResult<bool>;
    async fn owns_file(&self, session: String, id: String) -> StoreResult<bool>;
    async fn owns_output(&self, session: String, path: String) -> StoreResult<bool>;
    async fn owned_paths(&self, session: String) -> StoreResult<(Vec<String>, Vec<String>)>;
    async fn removable_outputs(
        &self,
        session: String,
        own: Option<PathBuf>,
    ) -> StoreResult<RemovableOutputs>;
    async fn claim_unowned(&self, generation: String) -> StoreResult<Vec<String>>;
    async fn forget_unowned(&self, id: String) -> StoreResult<()>;
    async fn recorded_files(&self, names: Vec<OsString>) -> StoreResult<Vec<bool>>;
    async fn recorded_outputs(&self, refs: Vec<String>) -> StoreResult<Vec<bool>>;
}

#[derive(Clone)]
pub(super) struct Files {
    db: Arc<dyn FileRecords>,
    blob: Arc<dyn BlobStore>,
    database_path: PathBuf,
    ctx: Ctx,
    root: usize,
    directory: OsString,
    generation: String,
    sweep: Arc<Notify>,
    swept: Arc<AtomicBool>,
    admission: Arc<Mutex<()>>,
    stopping: CancellationToken,
    tasks: TaskTracker,
}

fn file_error(code: SessionFileErrorCode, message: impl std::fmt::Display) -> SessionFileError {
    SessionFileError {
        code,
        message: message.to_string(),
    }
}
fn cancelled() -> SessionFileError {
    file_error(
        SessionFileErrorCode::Cancelled,
        "Session file put was cancelled",
    )
}
fn not_found() -> SessionFileError {
    file_error(SessionFileErrorCode::NotFound, "Session not found")
}
fn node_unavailable() -> SessionFileError {
    file_error(
        SessionFileErrorCode::NodeUnavailable,
        "the Session's resource node storage is unavailable",
    )
}
fn storage_failure(failure: FileError) -> SessionFileError {
    match failure {
        FileError::Closed { .. } => node_unavailable(),
        FileError::Cancelled { .. } => cancelled(),
        other => file_error(SessionFileErrorCode::Storage, other),
    }
}
fn blob_error(failure: BlobError) -> SessionFileError {
    match failure {
        BlobError::Missing(message) => file_error(SessionFileErrorCode::Missing, message),
        BlobError::Cancelled(message) => file_error(SessionFileErrorCode::Cancelled, message),
        BlobError::Unavailable(message) => {
            file_error(SessionFileErrorCode::NodeUnavailable, message)
        }
        BlobError::Storage(message) => file_error(SessionFileErrorCode::Storage, message),
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && !name.eq_ignore_ascii_case("auth.json")
        && !name.eq_ignore_ascii_case("auth.json.lock")
}

pub(super) fn parse_output_blob_ref(raw: &str) -> Option<&str> {
    let key = raw.strip_prefix(BLOB_REF_PREFIX)?;
    if !key.starts_with(EXEC_OUTPUT_PREFIX) || !valid_blob_key(key) {
        return None;
    }
    Some(key)
}

fn parse_session_file_blob_ref(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("blob:session-files/")?;
    let (file_id, trailing) = match rest.split_once('/') {
        Some((file_id, name)) => (file_id, Some(name)),
        None => (rest, None),
    };
    uuid::Uuid::parse_str(file_id).ok()?;
    if let Some(name) = trailing
        && !valid_blob_segment(name)
    {
        return None;
    }
    Some(file_id.to_owned())
}

fn session_exists(connection: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id = ?1)",
        [session_id],
        |row| row.get(0),
    )
}

fn resolve(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || has_relative_component(path) {
        return None;
    }
    let mut suffix: Vec<OsString> = Vec::new();
    let mut current = path;
    loop {
        match std::fs::canonicalize(current) {
            Ok(mut resolved) => {
                for name in suffix.iter().rev() {
                    resolved.push(name);
                }
                return Some(resolved);
            }
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
                let name = current.file_name()?;
                if Path::new(name)
                    .components()
                    .any(|component| !matches!(component, Component::Normal(_)))
                {
                    return None;
                }
                suffix.push(name.to_os_string());
                current = current.parent()?;
            }
            Err(_) => return None,
        }
    }
}

fn owned_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || has_relative_component(path) {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    (canonical == path).then_some(canonical)
}

fn has_relative_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
}

fn like_prefix(path: &Path, separator: char) -> String {
    let mut prefix = String::new();
    for character in path.to_string_lossy().chars() {
        push_like_literal(&mut prefix, character);
    }
    push_like_literal(&mut prefix, separator);
    prefix.push('%');
    prefix
}

fn push_like_literal(pattern: &mut String, character: char) {
    if matches!(character, '\\' | '%' | '_') {
        pattern.push('\\');
    }
    pattern.push(character);
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Commit {
    Owned,
    SessionGone,
    Superseded,
}

pub(super) fn share(connection: &Connection, source: &str, fork: &str) -> rusqlite::Result<usize> {
    connection.execute(
        "INSERT INTO session_file_owners (session_id, file_id) SELECT ?2, file_id FROM session_file_owners WHERE session_id = ?1",
        params![source, fork],
    )
}
pub(super) fn share_output(
    connection: &Connection,
    source: &str,
    fork: &str,
) -> rusqlite::Result<usize> {
    connection.execute(
        "INSERT INTO session_output_owners (session_id, path) SELECT ?2, path FROM session_output_owners WHERE session_id = ?1",
        params![source, fork],
    )
}
pub(super) fn release(connection: &Connection, session_id: &str) -> rusqlite::Result<usize> {
    connection.execute(
        "DELETE FROM session_file_owners WHERE session_id = ?1",
        [session_id],
    )
}

impl Files {
    #[cfg(feature = "testing")]
    pub(super) fn generation(&self) -> &str {
        &self.generation
    }

    pub(super) fn new(db: Arc<SqliteStorage>, ctx: Ctx, root: usize, sweep: Arc<Notify>) -> Self {
        let blob = Arc::new(LocalFsBlobStore::new(ctx.clone(), root, &db.path));
        Self::with_blob_store(db, blob, ctx, root, sweep)
    }

    pub(super) fn with_blob_store(
        db: Arc<SqliteStorage>,
        blob: Arc<dyn BlobStore>,
        ctx: Ctx,
        root: usize,
        sweep: Arc<Notify>,
    ) -> Self {
        let path = db.path.clone();
        Self::with_records(path, Arc::new(db), blob, ctx, root, sweep)
    }

    pub(super) fn with_postgres(
        db: Arc<SqliteStorage>,
        pg: Arc<PostgresStorage>,
        ctx: Ctx,
        root: usize,
        sweep: Arc<Notify>,
    ) -> Self {
        let blob = Arc::new(LocalFsBlobStore::new(ctx.clone(), root, &db.path));
        Self::with_postgres_and_blob_store(db, pg, blob, ctx, root, sweep)
    }

    pub(super) fn with_postgres_and_blob_store(
        db: Arc<SqliteStorage>,
        pg: Arc<PostgresStorage>,
        blob: Arc<dyn BlobStore>,
        ctx: Ctx,
        root: usize,
        sweep: Arc<Notify>,
    ) -> Self {
        Self::with_records(db.path.clone(), Arc::new(pg), blob, ctx, root, sweep)
    }

    fn with_records(
        database_path: PathBuf,
        db: Arc<dyn FileRecords>,
        blob: Arc<dyn BlobStore>,
        ctx: Ctx,
        root: usize,
        sweep: Arc<Notify>,
    ) -> Self {
        let mut directory = database_path
            .file_name()
            .expect("the native store path names a file")
            .to_os_string();
        directory.push(".session-files");
        Files {
            db,
            blob,
            database_path,
            ctx,
            root,
            directory,
            generation: uuid::Uuid::new_v4().to_string(),
            sweep,
            swept: Arc::new(AtomicBool::new(false)),
            admission: Arc::new(Mutex::new(())),
            stopping: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }
    }

    fn session_file_key(file_id: &str) -> String {
        format!("{SESSION_FILES_PREFIX}{file_id}")
    }

    fn session_file_put_key(&self, file_id: &str, name: &str) -> String {
        match self.blob.kind() {
            BlobKind::LocalFs => format!("{SESSION_FILES_PREFIX}{file_id}/{name}"),
            BlobKind::Remote => Self::session_file_key(file_id),
        }
    }

    pub(super) fn start(&self) {
        let files = self.clone();
        self.tasks.spawn(async move {
            loop {
                tokio::select! {
                    () = files.stopping.cancelled() => return,
                    () = files.sweep.notified() => {}
                }
                if files.sweep().await {
                    files.swept.store(true, Ordering::Release);
                }
            }
        });
    }

    pub(super) async fn close(&self) {
        {
            let _admission = self.admission.lock().unwrap();
            self.stopping.cancel();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }

    pub(super) async fn remove_output(
        &self,
        session_id: &str,
    ) -> dim_agent_runtime::Result<Vec<String>> {
        let session = session_id.to_owned();
        let own = self
            .database_path
            .parent()
            .map(|directory| {
                directory
                    .join(super::COMMAND_OUTPUT_DIRECTORY)
                    .join(session_id)
            })
            .ok_or_else(|| error("the native store path has no directory"))?;
        let removable = self.db.removable_outputs(session, Some(own)).await?;
        let remote = self.blob.kind() == BlobKind::Remote;
        let host = self.ctx.get::<HostPlatform>();
        let storage = self.ctx.get::<FileStorage>();
        for candidate in removable.local_directories {
            if remote && !candidate.exists() {
                continue;
            }
            if let Some(host) = host.as_ref() {
                match host
                    .remove_output_directory(RemoveOutputDirectoryRequest {
                        path: candidate.to_string_lossy().into_owned(),
                    })
                    .await
                {
                    Ok(()) => continue,
                    Err(HostPlatformError::Invalid(_) | HostPlatformError::InvalidPath { .. }) => {}
                    Err(failure) => return Err(error(failure.to_string())),
                }
            }
            let Some(storage) = storage.as_ref() else {
                if remote {
                    continue;
                }
                return Err(error("the Session's resource node storage is unavailable"));
            };
            let root_path = PathBuf::from(
                storage
                    .root_path(RootRef { root: self.root })
                    .await
                    .map_err(|failure| error(storage_failure(failure)))?
                    .path,
            );
            let relative = candidate.strip_prefix(&root_path).map_err(|_| {
                error(format!(
                    "output directory {} is outside the resource node's roots",
                    candidate.display()
                ))
            })?;
            if !relative.starts_with(super::COMMAND_OUTPUT_DIRECTORY)
                || relative == Path::new(super::COMMAND_OUTPUT_DIRECTORY)
            {
                return Err(error(format!(
                    "output directory {} is not a command output directory",
                    candidate.display()
                )));
            }
            FileStorage::remove_with_cancel(
                storage,
                &self.stopping,
                RemoveTarget::Path {
                    path: candidate.to_string_lossy().into_owned(),
                },
            )
            .await
            .map_err(|failure| error(storage_failure(failure)))?;
        }
        #[cfg(test)]
        tests::after_output_removal(session_id).await?;
        Ok(removable.blob_keys)
    }

    pub(super) async fn delete_unowned_output_blobs(&self, blob_keys: Vec<String>) {
        if blob_keys.is_empty() || !self.blob.is_available() {
            return;
        }
        let refs: Vec<String> = blob_keys
            .iter()
            .map(|key| format!("{BLOB_REF_PREFIX}{key}"))
            .collect();
        let recorded = match self.db.recorded_outputs(refs).await {
            Ok(recorded) => recorded,
            Err(failure) => {
                tracing::warn!(
                    error = %failure,
                    "Output blob post-delete check failed; deferring to sweep"
                );
                return;
            }
        };
        for (key, still_owned) in blob_keys.into_iter().zip(recorded) {
            if still_owned {
                continue;
            }
            if let Err(failure) = self.blob.delete(&key, &self.stopping).await {
                tracing::warn!(
                    key,
                    error = %failure,
                    "Output blob delete failed after metadata commit; deferring to sweep"
                );
            }
        }
    }

    pub(super) async fn register(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Result<(), SessionFileError> {
        if let Some(raw) = path.to_str()
            && raw.starts_with(BLOB_REF_PREFIX)
        {
            if parse_output_blob_ref(raw).is_none() {
                return Err(file_error(
                    SessionFileErrorCode::Invalid,
                    "invalid output blob reference",
                ));
            }
            let registered = self
                .db
                .register_output(session_id, raw.to_owned())
                .await
                .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
            return if registered { Ok(()) } else { Err(not_found()) };
        }
        let resolved = resolve(&path).ok_or_else(|| {
            file_error(
                SessionFileErrorCode::Invalid,
                "an output path must be absolute and resolvable",
            )
        })?;
        let path = resolved.into_os_string().into_string().map_err(|_| {
            file_error(
                SessionFileErrorCode::Invalid,
                "an output path must be UTF-8",
            )
        })?;
        let registered = self
            .db
            .register_output(session_id, path)
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        if registered { Ok(()) } else { Err(not_found()) }
    }

    pub(super) async fn owns(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Result<bool, SessionFileError> {
        if let Some(raw) = path.to_str()
            && raw.starts_with(BLOB_REF_PREFIX)
        {
            if let Some(file_id) = parse_session_file_blob_ref(raw) {
                return self
                    .db
                    .owns_file(session_id, file_id)
                    .await
                    .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure));
            }
            if parse_output_blob_ref(raw).is_some() {
                return self
                    .db
                    .owns_output(session_id, raw.to_owned())
                    .await
                    .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure));
            }
            return Ok(false);
        }
        if path.components().any(|component| {
            !matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        }) {
            return Ok(false);
        }
        if let Some(output) = owned_path(&path) {
            let owned = self
                .db
                .owns_output(session_id.clone(), output.to_string_lossy().into_owned())
                .await
                .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
            if owned {
                return Ok(true);
            }
        }
        if self.blob.kind() == BlobKind::Remote {
            return Ok(false);
        }

        let storage = self.ctx.get::<FileStorage>().ok_or_else(node_unavailable)?;
        let directory = PathBuf::from(
            storage
                .root_path(RootRef { root: self.root })
                .await
                .map_err(storage_failure)?
                .path,
        )
        .join(&self.directory);
        let directory = match tokio::fs::canonicalize(&directory).await {
            Ok(directory) => directory,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(file_error(SessionFileErrorCode::Storage, error)),
        };
        let Some(rest) = path.strip_prefix(&directory).ok() else {
            return Ok(false);
        };
        let Some(Component::Normal(name)) = rest.components().next() else {
            return Ok(false);
        };
        let Some(file_id) = name.to_str() else {
            return Ok(false);
        };
        self.db
            .owns_file(session_id, file_id.to_owned())
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))
    }

    pub(super) async fn owned_paths(
        &self,
        session_id: String,
    ) -> Result<Vec<PathBuf>, SessionFileError> {
        let directory = self.session_files_directory();
        let (files, outputs) = self
            .db
            .owned_paths(session_id)
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        let file_paths = files.into_iter().map(|file_id| match self.blob.kind() {
            BlobKind::LocalFs => directory.join(file_id),
            BlobKind::Remote => PathBuf::from(format!("blob:{SESSION_FILES_PREFIX}{file_id}")),
        });
        Ok(file_paths
            .chain(outputs.into_iter().map(PathBuf::from))
            .collect())
    }

    async fn check_owned_file(
        &self,
        session_id: String,
        file_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, SessionFileError> {
        if self.stopping.is_cancelled() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        if uuid::Uuid::parse_str(file_id).is_err() {
            return Err(file_error(SessionFileErrorCode::Invalid, "Invalid file id"));
        }
        let owned = self
            .db
            .owns_file(session_id, file_id.to_owned())
            .await
            .map_err(|error| file_error(SessionFileErrorCode::Storage, error))?;
        if !owned {
            return Err(file_error(
                SessionFileErrorCode::NotFound,
                "Session file not found",
            ));
        }
        Ok(Self::session_file_key(file_id))
    }

    fn session_files_directory(&self) -> PathBuf {
        self.database_path.with_file_name(&self.directory)
    }

    async fn reserve_output_ref(
        &self,
        session_id: String,
        name: String,
    ) -> Result<Option<String>, SessionFileError> {
        if self.blob.kind() == BlobKind::LocalFs {
            return Ok(None);
        }
        if !valid_blob_segment(&session_id) || !valid_blob_segment(&name) {
            return Err(file_error(
                SessionFileErrorCode::Invalid,
                "invalid output blob identity",
            ));
        }
        let blob_ref = format!("{BLOB_REF_PREFIX}{EXEC_OUTPUT_PREFIX}{session_id}/{name}");
        let registered = self
            .db
            .register_output(session_id, blob_ref.clone())
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        if registered {
            Ok(Some(blob_ref))
        } else {
            Err(not_found())
        }
    }

    async fn run_blob<T>(
        &self,
        cancel: &CancellationToken,
        op: impl Future<Output = Result<T, BlobError>>,
    ) -> Result<T, BlobError> {
        tokio::select! {
            biased;
            () = self.stopping.cancelled() => {
                Err(BlobError::Cancelled("Session file operation cancelled".into()))
            }
            () = cancel.cancelled() => {
                Err(BlobError::Cancelled("Session file operation cancelled".into()))
            }
            result = op => result,
        }
    }

    async fn store_output_file(
        &self,
        session_id: String,
        name: String,
        source: PathBuf,
        cancel: CancellationToken,
    ) -> Result<Option<String>, SessionFileError> {
        if self.blob.kind() == BlobKind::LocalFs {
            return Ok(None);
        }
        if self.stopping.is_cancelled() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        if !valid_blob_segment(&session_id) || !valid_blob_segment(&name) {
            return Err(file_error(
                SessionFileErrorCode::Invalid,
                "invalid output blob identity",
            ));
        }
        let call = cancel.child_token();
        let task = {
            let _admission = self.admission.lock().unwrap();
            if self.stopping.is_cancelled() {
                return Err(cancelled());
            }
            let files = self.clone();
            let call = call.clone();
            self.tasks.spawn(async move {
                if !files.swept.load(Ordering::Acquire) {
                    files.sweep.notify_one();
                }
                let key = format!("{EXEC_OUTPUT_PREFIX}{session_id}/{name}");
                let blob_ref = format!("{BLOB_REF_PREFIX}{key}");
                let registered = files
                    .db
                    .register_output(session_id.clone(), blob_ref.clone())
                    .await
                    .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
                if !registered {
                    return Err(not_found());
                }
                files
                    .run_blob(
                        &call,
                        files.blob.put(
                            &key,
                            BlobPutSource::File {
                                path: source,
                                max_bytes: OUTPUT_FILE_MAX_BYTES,
                            },
                            &call,
                        ),
                    )
                    .await
                    .map_err(blob_error)?;
                let still_owned = files
                    .db
                    .owns_output(session_id, blob_ref.clone())
                    .await
                    .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
                if !still_owned {
                    let _ = files.blob.delete(&key, &files.stopping).await;
                    files.sweep.notify_one();
                    return Err(not_found());
                }
                Ok(Some(blob_ref))
            })
        };
        let _dropped = call.drop_guard();
        task.await
            .unwrap_or_else(|join| Err(file_error(SessionFileErrorCode::Storage, join)))
    }

    async fn read_output_blob_range(
        &self,
        session_id: String,
        output_ref: String,
        offset: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<OutputBlobRange, SessionFileError> {
        if self.stopping.is_cancelled() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        let key = parse_output_blob_ref(&output_ref)
            .ok_or_else(|| {
                file_error(
                    SessionFileErrorCode::Invalid,
                    "invalid output blob reference",
                )
            })?
            .to_owned();
        let owned = self
            .db
            .owns_output(session_id, output_ref)
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        if !owned {
            return Err(file_error(
                SessionFileErrorCode::NotFound,
                "Session output not found",
            ));
        }
        let range = self
            .run_blob(
                &cancel,
                self.blob.get_range(&key, offset, Some(length), &cancel),
            )
            .await
            .map_err(blob_error)?;
        Ok(OutputBlobRange {
            bytes: range.bytes,
            total_bytes: range.total_bytes,
        })
    }
}

impl SessionFilesService for Files {
    fn uses_blob_store(&self) -> bool {
        self.blob.kind() == BlobKind::Remote
    }

    fn reserve_output(
        &self,
        session_id: String,
        name: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, SessionFileError>> + Send + '_>> {
        Box::pin(self.reserve_output_ref(session_id, name))
    }

    fn store_output(
        &self,
        session_id: String,
        name: String,
        source: PathBuf,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, SessionFileError>> + Send + '_>> {
        Box::pin(self.store_output_file(session_id, name, source, cancel))
    }

    fn read_output_range(
        &self,
        session_id: String,
        output_ref: String,
        offset: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<OutputBlobRange, SessionFileError>> + Send + '_>> {
        Box::pin(self.read_output_blob_range(session_id, output_ref, offset, length, cancel))
    }

    fn import(
        &self,
        session_id: String,
        name: String,
        source: String,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<StoredSessionFile, SessionFileError>> + Send + '_>>
    {
        Box::pin(async move {
            if !valid_name(&name) || !Path::new(&source).is_absolute() {
                return Err(file_error(
                    SessionFileErrorCode::Invalid,
                    "Invalid import name or source path",
                ));
            }
            let metadata = tokio::fs::metadata(&source)
                .await
                .map_err(|e| file_error(SessionFileErrorCode::Invalid, e))?;
            if !metadata.is_file() {
                return Err(file_error(
                    SessionFileErrorCode::Invalid,
                    "Source must be a regular file",
                ));
            }
            if metadata.len() > MAX_BYTES as u64 {
                return Err(file_error(
                    SessionFileErrorCode::TooLarge,
                    "Session file exceeds 16 MiB",
                ));
            }
            let call = cancel.child_token();
            let task = {
                let _admission = self.admission.lock().unwrap();
                if self.stopping.is_cancelled() {
                    return Err(cancelled());
                }
                let files = self.clone();
                let call = call.clone();
                self.tasks.spawn(async move {
                    files
                        .put_import(
                            session_id,
                            name,
                            BlobPutSource::File {
                                path: source.into(),
                                max_bytes: MAX_BYTES as u64,
                            },
                            call,
                        )
                        .await
                })
            };
            let _dropped = call.drop_guard();
            task.await
                .unwrap_or_else(|join| Err(file_error(SessionFileErrorCode::Storage, join)))
        })
    }

    fn size(
        &self,
        session_id: String,
        file_id: String,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u64, SessionFileError>> + Send + '_>> {
        Box::pin(async move {
            let key = self.check_owned_file(session_id, &file_id, &cancel).await?;
            let meta = self
                .run_blob(&cancel, self.blob.head(&key, &cancel))
                .await
                .map_err(blob_error)?;
            Ok(meta.size)
        })
    }

    fn read(
        &self,
        session_id: String,
        file_id: String,
        offset: u64,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SessionFileError>> + Send + '_>> {
        Box::pin(async move {
            let key = self.check_owned_file(session_id, &file_id, &cancel).await?;
            self.run_blob(&cancel, self.blob.head(&key, &cancel))
                .await
                .map_err(blob_error)?;
            #[cfg(any(test, feature = "testing"))]
            read_gap_fire(&file_id, &cancel).await;
            let range = self
                .run_blob(
                    &cancel,
                    self.blob.get_range(&key, offset, Some(PAGE_LIMIT), &cancel),
                )
                .await
                .map_err(|failure| match failure {
                    BlobError::Missing(_) => {
                        file_error(SessionFileErrorCode::Disappeared, "Session file not found")
                    }
                    other => blob_error(other),
                })?;
            Ok(range.bytes)
        })
    }

    fn put(
        &self,
        session_id: String,
        name: String,
        content: Vec<u8>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<StoredSessionFile, SessionFileError>> + Send + '_>>
    {
        Box::pin(async move {
            if !valid_name(&name) {
                return Err(file_error(
                    SessionFileErrorCode::Invalid,
                    "a Session file name is 1 to 64 of A-Z, a-z, 0-9, '.', '_' and '-', without a leading dot, and not auth.json",
                ));
            }
            if content.len() > MAX_BYTES {
                return Err(file_error(
                    SessionFileErrorCode::TooLarge,
                    "a Session file holds at most 16 MiB",
                ));
            }
            let call = cancel.child_token();
            let task = {
                let _admission = self.admission.lock().unwrap();
                if self.stopping.is_cancelled() {
                    return Err(cancelled());
                }
                let files = self.clone();
                let call = call.clone();
                self.tasks.spawn(async move {
                    files
                        .put_import(session_id, name, BlobPutSource::Bytes(content), call)
                        .await
                })
            };
            let _dropped = call.drop_guard();
            task.await
                .unwrap_or_else(|join| Err(file_error(SessionFileErrorCode::Storage, join)))
        })
    }

    fn register(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionFileError>> + Send + '_>> {
        Box::pin(Files::register(self, session_id, path))
    }

    fn owns(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Pin<Box<dyn Future<Output = Result<bool, SessionFileError>> + Send + '_>> {
        Box::pin(Files::owns(self, session_id, path))
    }

    fn owned_paths(
        &self,
        session_id: String,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<PathBuf>, SessionFileError>> + Send + '_>> {
        Box::pin(Files::owned_paths(self, session_id))
    }
}

impl Files {
    async fn put_import(
        &self,
        session_id: String,
        name: String,
        source: BlobPutSource,
        cancel: CancellationToken,
    ) -> Result<StoredSessionFile, SessionFileError> {
        let stopped = || cancel.is_cancelled() || self.stopping.is_cancelled();
        if stopped() {
            return Err(cancelled());
        }
        if !self.swept.load(Ordering::Acquire) {
            self.sweep.notify_one();
        }
        let file_id = uuid::Uuid::new_v4().to_string();
        let put_key = self.session_file_put_key(&file_id, &name);
        let local_path = self
            .blob
            .resolve_local_path(&put_key)
            .await
            .map_err(blob_error)?;

        let pending = self
            .db
            .reserve_file(session_id.clone(), file_id.clone(), self.generation.clone())
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        if !pending {
            return Err(not_found());
        }

        let bytes = match self
            .run_blob(&cancel, self.blob.put(&put_key, source, &cancel))
            .await
        {
            Ok(bytes) => bytes,
            Err(failure) => {
                self.abandon(&file_id).await;
                return Err(blob_error(failure));
            }
        };
        #[cfg(test)]
        tests::before_commit(&session_id);
        if stopped() {
            self.abandon(&file_id).await;
            return Err(cancelled());
        }

        let committed = self
            .db
            .commit_file(session_id, file_id.clone(), self.generation.clone())
            .await;
        match committed {
            Ok(Commit::Owned) => Ok(StoredSessionFile {
                path: local_path.unwrap_or_else(|| {
                    PathBuf::from(format!(
                        "{BLOB_REF_PREFIX}{SESSION_FILES_PREFIX}{file_id}/{name}"
                    ))
                }),
                file_id,
                bytes,
            }),
            Ok(Commit::SessionGone) => {
                self.abandon(&file_id).await;
                Err(not_found())
            }
            Ok(Commit::Superseded) => Err(cancelled()),
            Err(failure) => {
                self.abandon(&file_id).await;
                Err(file_error(SessionFileErrorCode::Storage, failure))
            }
        }
    }

    async fn abandon(&self, file_id: &str) {
        let abandoned = self
            .db
            .abandon_file(file_id.to_owned(), self.generation.clone())
            .await;
        match abandoned {
            Ok(_) => self.sweep.notify_one(),
            Err(failure) => {
                tracing::warn!(file_id, error = %failure, "Session file left pending for the next generation");
            }
        }
    }

    pub(super) async fn sweep(&self) -> bool {
        if !self.blob.is_available() {
            return false;
        }
        let cancel = &self.stopping;
        let unowned = match self.db.claim_unowned(self.generation.clone()).await {
            Ok(unowned) => unowned,
            Err(failure) => {
                tracing::warn!(error = %failure, "Session file sweep could not read unowned files");
                return false;
            }
        };
        for file_id in unowned {
            let key = Self::session_file_key(&file_id);
            match self.blob.delete(&key, cancel).await {
                Ok(()) => {}
                Err(BlobError::Cancelled(_) | BlobError::Unavailable(_)) => return false,
                Err(failure) => {
                    tracing::warn!(file_id, error = %failure, "Session file kept for the next sweep");
                    continue;
                }
            }
            let deleted = self.db.forget_unowned(file_id.clone()).await;
            if let Err(failure) = deleted {
                tracing::warn!(file_id, error = %failure, "Session file row kept for the next sweep");
            }
        }

        let mut cursor = None;
        loop {
            let page = match self
                .blob
                .list(SESSION_FILES_PREFIX, cursor.as_deref(), cancel)
                .await
            {
                Ok(page) => page,
                Err(BlobError::Cancelled(_) | BlobError::Unavailable(_)) => return false,
                Err(failure) => {
                    tracing::warn!(error = %failure, "Session file sweep could not list stored objects");
                    return false;
                }
            };
            if !page.keys.is_empty() {
                let entries: Vec<(String, OsString)> = page
                    .keys
                    .into_iter()
                    .filter_map(|key| {
                        let rest = key.strip_prefix(SESSION_FILES_PREFIX)?;
                        let entry = rest.split('/').next()?;
                        (!entry.is_empty()).then(|| (key.clone(), OsString::from(entry)))
                    })
                    .collect();
                let names: Vec<OsString> = entries.iter().map(|(_, name)| name.clone()).collect();
                let recorded = match self.db.recorded_files(names).await {
                    Ok(recorded) => recorded,
                    Err(failure) => {
                        tracing::warn!(error = %failure, "Session file sweep could not read its rows");
                        return false;
                    }
                };
                for ((key, _), recorded) in entries.into_iter().zip(recorded) {
                    if !recorded {
                        match self.blob.delete(&key, cancel).await {
                            Ok(()) => {}
                            Err(BlobError::Cancelled(_) | BlobError::Unavailable(_)) => {
                                return false;
                            }
                            Err(failure) => {
                                tracing::warn!(key, error = %failure, "Session file kept for the next sweep");
                            }
                        }
                    }
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }

        if self.blob.kind() == BlobKind::Remote {
            let mut output_cursor = None;
            loop {
                let page = match self
                    .blob
                    .list(EXEC_OUTPUT_PREFIX, output_cursor.as_deref(), cancel)
                    .await
                {
                    Ok(page) => page,
                    Err(BlobError::Cancelled(_) | BlobError::Unavailable(_)) => return false,
                    Err(failure) => {
                        tracing::warn!(error = %failure, "Output blob sweep could not list stored objects");
                        return false;
                    }
                };
                if !page.keys.is_empty() {
                    let refs: Vec<String> = page
                        .keys
                        .iter()
                        .map(|key| format!("{BLOB_REF_PREFIX}{key}"))
                        .collect();
                    let recorded = match self.db.recorded_outputs(refs).await {
                        Ok(recorded) => recorded,
                        Err(failure) => {
                            tracing::warn!(error = %failure, "Output blob sweep could not read owner rows");
                            return false;
                        }
                    };
                    for (key, recorded) in page.keys.into_iter().zip(recorded) {
                        if !recorded {
                            match self.blob.delete(&key, cancel).await {
                                Ok(()) => {}
                                Err(BlobError::Cancelled(_) | BlobError::Unavailable(_)) => {
                                    return false;
                                }
                                Err(failure) => {
                                    tracing::warn!(key, error = %failure, "Output blob kept for the next sweep");
                                }
                            }
                        }
                    }
                }
                match page.next_cursor {
                    Some(next) => output_cursor = Some(next),
                    None => break,
                }
            }
        }
        true
    }
}

#[async_trait::async_trait]
impl FileRecords for Arc<SqliteStorage> {
    async fn removable_outputs(
        &self,
        session: String,
        own: Option<PathBuf>,
    ) -> StoreResult<RemovableOutputs> {
        self.run_read(move |connection| {
            let mut local_candidates = BTreeSet::new();
            if let Some(own) = own {
                local_candidates.insert(own);
            }
            let mut blob_candidates = BTreeSet::new();
            let mut query = connection
                .prepare("SELECT path FROM session_output_owners WHERE session_id = ?1")
                .map_err(error)?;
            for path in query
                .query_map([&session], |row| row.get::<_, String>(0))
                .map_err(error)?
            {
                let path = path.map_err(error)?;
                if path.starts_with(BLOB_REF_PREFIX) {
                    blob_candidates.insert(path);
                } else if let Some(directory) = Path::new(&path).parent() {
                    local_candidates.insert(directory.to_path_buf());
                }
            }
            let mut local_directories = Vec::new();
            for candidate in local_candidates {
                let text = candidate.to_string_lossy();
                let prefix = like_prefix(&candidate, std::path::MAIN_SEPARATOR);
                let shared: bool = connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session_output_owners WHERE session_id <> ?1 AND (path = ?2 OR path LIKE ?3 ESCAPE '\\'))",
                        params![session, text, prefix],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if !shared {
                    local_directories.push(candidate);
                }
            }
            let mut blob_keys = Vec::new();
            for candidate in blob_candidates {
                let shared: bool = connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session_output_owners WHERE session_id <> ?1 AND path = ?2)",
                        params![session, candidate],
                        |row| row.get(0),
                    )
                    .map_err(error)?;
                if !shared
                    && let Some(key) = parse_output_blob_ref(&candidate)
                {
                    blob_keys.push(key.to_owned());
                }
            }
            Ok(RemovableOutputs {
                local_directories,
                blob_keys,
            })
        })
        .await
    }

    async fn claim_unowned(&self, generation: String) -> StoreResult<Vec<String>> {
        self.run(move |connection| {
            connection
                .execute(
                    "UPDATE session_files SET writer = NULL WHERE node IS NULL AND writer <> ?1",
                    [generation],
                )
                .map_err(error)?;
            let mut query = connection
                .prepare(
                    "SELECT file_id FROM session_files f WHERE node IS NULL AND writer IS NULL
                 AND NOT EXISTS (SELECT 1 FROM session_file_owners o WHERE o.file_id = f.file_id)",
                )
                .map_err(error)?;
            query
                .query_map([], |row| row.get(0))
                .map_err(error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(error)
        })
        .await
    }

    async fn forget_unowned(&self, id: String) -> StoreResult<()> {
        self.run(move |connection| {
            connection.execute("DELETE FROM session_files WHERE file_id = ?1 AND writer IS NULL AND NOT EXISTS (SELECT 1 FROM session_file_owners WHERE file_id = ?1)", [id]).map_err(error)?;
            Ok(())
        }).await
    }

    async fn recorded_files(&self, names: Vec<OsString>) -> StoreResult<Vec<bool>> {
        self.run_read(move |connection| {
            let mut query = connection
                .prepare("SELECT EXISTS(SELECT 1 FROM session_files WHERE file_id = ?1)")
                .map_err(error)?;
            names
                .iter()
                .map(|name| match name.to_str() {
                    Some(name) => query.query_row([name], |row| row.get(0)).map_err(error),
                    None => Ok(false),
                })
                .collect()
        })
        .await
    }

    async fn recorded_outputs(&self, refs: Vec<String>) -> StoreResult<Vec<bool>> {
        self.run_read(move |connection| {
            let mut query = connection
                .prepare("SELECT EXISTS(SELECT 1 FROM session_output_owners WHERE path = ?1)")
                .map_err(error)?;
            refs.iter()
                .map(|item| query.query_row([item], |row| row.get(0)).map_err(error))
                .collect()
        })
        .await
    }

    async fn abandon_file(
        &self,
        id: String,
        generation: String,
    ) -> dim_agent_runtime::Result<usize> {
        self.run(move |connection| {
            connection
                .execute(
                    "UPDATE session_files SET writer = NULL WHERE file_id = ?1 AND writer = ?2",
                    params![id, generation],
                )
                .map_err(error)
        })
        .await
    }

    async fn commit_file(
        &self,
        session: String,
        id: String,
        generation: String,
    ) -> dim_agent_runtime::Result<Commit> {
        self.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(error)?;
            if !session_exists(&tx, &session).map_err(error)? {
                return Ok(Commit::SessionGone);
            }
            if tx
                .execute(
                    "UPDATE session_files SET writer = NULL WHERE file_id = ?1 AND writer = ?2",
                    params![id, generation],
                )
                .map_err(error)?
                == 0
            {
                return Ok(Commit::Superseded);
            }
            tx.execute(
                "INSERT INTO session_file_owners (session_id, file_id) VALUES (?1, ?2)",
                params![session, id],
            )
            .map_err(error)?;
            tx.commit().map_err(error)?;
            Ok(Commit::Owned)
        })
        .await
    }

    async fn reserve_file(
        &self,
        session: String,
        id: String,
        generation: String,
    ) -> dim_agent_runtime::Result<bool> {
        self.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(error)?;
            if !session_exists(&tx, &session).map_err(error)? {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO session_files (file_id, node, writer) VALUES (?1, NULL, ?2)",
                params![id, generation],
            )
            .map_err(error)?;
            tx.commit().map_err(error)?;
            Ok(true)
        })
        .await
    }

    async fn register_output(
        &self,
        session: String,
        path: String,
    ) -> dim_agent_runtime::Result<bool> {
        self.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(error)?;
            if !session_exists(&tx, &session).map_err(error)? {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO session_output_owners (session_id, path) VALUES (?1, ?2) ON CONFLICT(session_id, path) DO NOTHING",
                params![session, path],
            )
            .map_err(error)?;
            tx.commit().map_err(error)?;
            Ok(true)
        })
        .await
    }

    async fn owns_output(&self, id: String, text: String) -> dim_agent_runtime::Result<bool> {
        self.run_read(move |connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_output_owners WHERE session_id = ?1 AND path = ?2)",
                    params![id, text],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
    }

    async fn owns_file(
        &self,
        session_id: String,
        file_id: String,
    ) -> dim_agent_runtime::Result<bool> {
        self.run_read(move |connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_file_owners WHERE session_id = ?1 AND file_id = ?2)",
                    params![session_id, file_id],
                    |row| row.get(0),
                )
                .map_err(error)
        })
        .await
    }

    async fn owned_paths(
        &self,
        session_id: String,
    ) -> dim_agent_runtime::Result<(Vec<String>, Vec<String>)> {
        self.run_read(move |connection| {
            let files: Vec<String> = connection
                .prepare("SELECT file_id FROM session_file_owners WHERE session_id = ?1 ORDER BY file_id")
                .map_err(error)?
                .query_map([&session_id], |row| row.get(0))
                .map_err(error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(error)?;
            let outputs: Vec<String> = connection
                .prepare("SELECT path FROM session_output_owners WHERE session_id = ?1 ORDER BY path")
                .map_err(error)?
                .query_map([&session_id], |row| row.get(0))
                .map_err(error)?
                .collect::<rusqlite::Result<_>>()
                .map_err(error)?;
            Ok((files, outputs))
        })
        .await
    }
}

#[cfg(test)]
mod tests;
