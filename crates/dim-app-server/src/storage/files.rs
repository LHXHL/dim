//! SessionStore's Session files ([design](../../../../docs/design/appserver/session-files.md)):
//! immutable files at `<db>.session-files/<fileId>/<name>` on the Session's
//! resource node, owned by `session_file_owners` rows in the native store.
//!
//! A put is two write transactions around the file write. Txn 1 records the
//! file as pending under this SessionStore generation `G`; txn 2 makes it
//! owned only while the Session exists and the row is still pending under
//! `G`. The record store orders both against Session fork and delete, so no in-memory
//! lock is needed.
//!
//! A background sweep removes what no row owns: rows pending under a dead
//! generation, which it claims first, unowned rows, and directory entries
//! with no row at all, such as a directory a power loss restored after its
//! row was deleted.
use super::{SqliteStorage, postgres::PostgresStorage, sqlite::error};
use dim_agent_capabilities::{
    file_storage::{
        Bytes, FileError, FileStorage, ImportRequest, PathRequest, Permissions, ReadRequest,
        RootRef, WriteRequest,
    },
    host::{SessionFileError, SessionFileErrorCode, SessionFilesService, StoredSessionFile},
    host_platform::{HostPlatform, HostPlatformError, RemoveOutputDirectoryRequest},
};
use dim_agent_runtime::Result as StoreResult;
use rusqlite::{Connection, TransactionBehavior, params};
use rutis::Ctx;
use rutis::host::CtxHost;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    future::Future,
    ops::ControlFlow,
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// One file's limit: a put is one message, and storage holds it in memory.
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;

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
    async fn removable_outputs(&self, session: String, own: PathBuf) -> StoreResult<Vec<PathBuf>>;
    async fn claim_unowned(&self, generation: String) -> StoreResult<Vec<String>>;
    async fn forget_unowned(&self, id: String) -> StoreResult<()>;
    async fn recorded_files(&self, names: Vec<OsString>) -> StoreResult<Vec<bool>>;
}

/// The `sessionFiles` service of one SessionStore generation.
#[derive(Clone)]
pub(super) struct Files {
    db: Arc<dyn FileRecords>,
    database_path: PathBuf,
    /// SessionStore's own context: each call reads the node's FileStorage,
    /// so a FileStorage reload reloads nothing above it.
    ctx: Ctx,
    /// The FileStorage root of the database directory.
    root: usize,
    /// `<db>.session-files`, the directory below that root.
    directory: OsString,
    /// This generation's writer id.
    generation: String,
    /// Schedules a sweep; a request during a sweep schedules one more pass.
    sweep: Arc<Notify>,
    /// A sweep of this generation reached every row and entry. Until then
    /// every put schedules one, so a sweep stopped by an unavailable node is
    /// retried by the next put.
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
/// A FileStorage failure while the file is written.
fn storage_failure(failure: FileError) -> SessionFileError {
    match failure {
        FileError::Closed { .. } => node_unavailable(),
        FileError::Cancelled { .. } => cancelled(),
        other => file_error(SessionFileErrorCode::Storage, other),
    }
}

/// `[A-Za-z0-9._-]{1,64}` without a leading dot, never FileStorage's account
/// file or marker in any letter case: `auth.json` would switch replacement to
/// the account-marker protocol.
pub(super) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && !name.eq_ignore_ascii_case("auth.json")
        && !name.eq_ignore_ascii_case("auth.json.lock")
}

/// Written once, read-only: a guard against `write` and `edit`, not isolation.
fn session_exists(connection: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id = ?1)",
        [session_id],
        |row| row.get(0),
    )
}

/// The resolved form used by registration: the longest existing prefix is
/// canonicalized and the remaining normal components are appended. A relative
/// path, `.`, `..`, or an unresolvable prefix has no form (ADR 013 D3).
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

/// The canonical form of an existing path that reaches its target without a
/// symlink. `owns` uses it: a `..` or a symlinked component has no owned form
/// (ADR 013 D3). Registration stores the canonical form, so `owns` receives
/// one from a caller that resolved the path first.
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

/// `path` followed by `separator` and `%`, escaped for a `LIKE` pattern with
/// `ESCAPE '\'`. The separator is escaped like any other literal: on Windows
/// it is `\`, which would otherwise escape the wildcard (ADR 013 D4).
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

/// How txn 2 ended.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Commit {
    Owned,
    SessionGone,
    /// A sweep of a later generation claimed the row.
    Superseded,
}

/// S5c's fork step, run inside the fork's own transaction: the fork owns
/// every file its source owns. No file is touched, so a fork succeeds while
/// the node is offline.
pub(super) fn share(connection: &Connection, source: &str, fork: &str) -> rusqlite::Result<usize> {
    connection.execute(
        "INSERT INTO session_file_owners (session_id, file_id) SELECT ?2, file_id FROM session_file_owners WHERE session_id = ?1",
        params![source, fork],
    )
}
/// ADR 013 D4: the fork copies the source's output rows in its transaction.
/// A registered path need not exist yet: `run_background` registers an output
/// path before the command writes it.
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
/// The delete and creation-rollback step, run inside their transaction
/// before the Session's own rows: the Session stops owning its files. After
/// the commit, a file whose last owner it was is unowned and the caller
/// schedules a sweep. Returns the number of released files.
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
        let path = db.path.clone();
        Self::with_records(path, Arc::new(db), ctx, root, sweep)
    }

    pub(super) fn with_postgres(
        db: Arc<SqliteStorage>,
        pg: Arc<PostgresStorage>,
        ctx: Ctx,
        root: usize,
        sweep: Arc<Notify>,
    ) -> Self {
        Self::with_records(db.path.clone(), Arc::new(pg), ctx, root, sweep)
    }

    fn with_records(
        database_path: PathBuf,
        db: Arc<dyn FileRecords>,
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

    /// Starts this generation's sweeper, which sweeps the control node
    /// whenever a sweep is scheduled. At most one sweep runs at a time.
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

    /// Cancels admitted puts and the sweep, and waits until each put has
    /// committed or abandoned its file. Removal is retry-safe, so a sweep
    /// cut short is resumed by a later one.
    pub(super) async fn close(&self) {
        {
            let _admission = self.admission.lock().unwrap();
            self.stopping.cancel();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }

    /// S5c's delete step: removes every output directory the Session needs
    /// (ADR 013 D4): its own `<database directory>/command-output/<session>`
    /// and the directory of every path it has a row for, except one another
    /// Session of this database still names a path under. An absent directory
    /// counts as removed. Each removal is durable before the caller commits
    /// the row deletion. Fails without the node's FileStorage, without
    /// HostPlatform for a shell directory, or with `Locked` or
    /// `DirectoryNotEmpty` while a writer outside the closed Session holds
    /// an entry; the delete is then retried.
    pub(super) async fn remove_output(&self, session_id: &str) -> dim_agent_runtime::Result<()> {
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
        let candidates = self.db.removable_outputs(session, own).await?;
        let storage = self
            .ctx
            .get::<FileStorage>()
            .ok_or_else(|| error("the Session's resource node storage is unavailable"))?;
        let host = self.ctx.get::<HostPlatform>();
        for candidate in candidates {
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
            let caller = Ctx::root().map_err(|_| error("file storage is unavailable"))?;
            storage
                .remove(
                    &caller,
                    dim_agent_capabilities::file_storage::RemoveTarget::Path {
                        path: candidate.to_string_lossy().into_owned(),
                    },
                )
                .await
                .map_err(|failure| error(storage_failure(failure)))?;
        }
        #[cfg(test)]
        tests::after_output_removal(session_id).await?;
        Ok(())
    }

    /// ADR 013 D2: records `path` as output owned by `session_id` before the
    /// tool result hands it to the model. A repeated path is a no-op; a
    /// missing Session fails.
    pub(super) async fn register(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Result<(), SessionFileError> {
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

    /// ADR 013 D3: resolves `path` and answers from both ownership tables.
    /// An exact output row owns its path; a Session file path is owned while
    /// it stays inside `<db>.session-files/<fileId>/` of an owned file id.
    /// An unresolvable path is unowned.
    pub(super) async fn owns(
        &self,
        session_id: String,
        path: PathBuf,
    ) -> Result<bool, SessionFileError> {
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

    /// ADR 013 D3: the directory of every Session file the Session owns and
    /// every output path it owns.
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
        Ok(files
            .into_iter()
            .map(|file_id| directory.join(file_id))
            .chain(outputs.into_iter().map(PathBuf::from))
            .collect())
    }

    async fn owned_file(
        &self,
        session_id: String,
        file_id: String,
        cancel: &CancellationToken,
    ) -> Result<(String, u64), SessionFileError> {
        if self.stopping.is_cancelled() || cancel.is_cancelled() {
            return Err(cancelled());
        }
        if uuid::Uuid::parse_str(&file_id).is_err() {
            return Err(file_error(SessionFileErrorCode::Invalid, "Invalid file id"));
        }
        let owned = self
            .db
            .owns_file(session_id, file_id.clone())
            .await
            .map_err(|error| file_error(SessionFileErrorCode::Storage, error))?;
        if !owned {
            return Err(file_error(
                SessionFileErrorCode::NotFound,
                "Session file not found",
            ));
        }
        let storage = self.ctx.get::<FileStorage>().ok_or_else(node_unavailable)?;
        let directory = PathBuf::from(
            storage
                .root_path(RootRef { root: self.root })
                .await
                .map_err(storage_failure)?
                .path,
        )
        .join(&self.directory)
        .join(&file_id);
        let entries = storage
            .list(PathRequest {
                path: directory.to_string_lossy().into_owned(),
            })
            .await
            .map_err(storage_failure)?
            .entries;
        let entry = entries
            .into_iter()
            .find(|entry| entry.kind == dim_agent_capabilities::file_storage::EntryKind::File)
            .ok_or_else(|| file_error(SessionFileErrorCode::Storage, "Session file is missing"))?;
        let path = directory.join(entry.name.as_os());
        let stat = storage
            .stat(PathRequest {
                path: path.to_string_lossy().into_owned(),
            })
            .await
            .map_err(storage_failure)?;
        if stat.kind != dim_agent_capabilities::file_storage::StatKind::File {
            return Err(file_error(
                SessionFileErrorCode::Storage,
                "Session file is missing",
            ));
        }
        let _ = cancel;
        Ok((path.to_string_lossy().into_owned(), stat.size))
    }

    fn session_files_directory(&self) -> PathBuf {
        self.database_path.with_file_name(&self.directory)
    }
}

impl SessionFilesService for Files {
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
                        .put_import(session_id, name, ImportContent::Path(source.into()), call)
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
        Box::pin(async move { Ok(self.owned_file(session_id, file_id, &cancel).await?.1) })
    }

    fn read(
        &self,
        session_id: String,
        file_id: String,
        offset: u64,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SessionFileError>> + Send + '_>> {
        Box::pin(async move {
            let storage = self.ctx.get::<FileStorage>().ok_or_else(node_unavailable)?;
            let (path, _) = self.owned_file(session_id, file_id, &cancel).await?;
            let reply = storage
                .read(ReadRequest {
                    path,
                    offset: Some(offset),
                    length: Some(dim_agent_capabilities::file_storage::PAGE_LIMIT),
                })
                .await
                .map_err(storage_failure)?;
            let data = reply.data.ok_or_else(|| {
                file_error(SessionFileErrorCode::NotFound, "Session file not found")
            })?;
            data.decode().map_err(storage_failure)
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
                        .put_import(session_id, name, ImportContent::Bytes(content), call)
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

enum ImportContent {
    Bytes(Vec<u8>),
    Path(PathBuf),
}

impl Files {
    async fn put_import(
        &self,
        session_id: String,
        name: String,
        content: ImportContent,
        cancel: CancellationToken,
    ) -> Result<StoredSessionFile, SessionFileError> {
        let stopped = || cancel.is_cancelled() || self.stopping.is_cancelled();
        if stopped() {
            return Err(cancelled());
        }
        if !self.swept.load(Ordering::Acquire) {
            self.sweep.notify_one();
        }
        let storage = self.ctx.get::<FileStorage>().ok_or_else(node_unavailable)?;
        let file_id = uuid::Uuid::new_v4().to_string();
        let file_directory = Path::new(&self.directory).join(&file_id);
        let root = match storage.root_path(RootRef { root: self.root }).await {
            Ok(reply) => PathBuf::from(reply.path),
            Err(FileError::Closed { .. }) => return Err(node_unavailable()),
            Err(other) => return Err(storage_failure(other)),
        };
        let directory = root.join(&self.directory);
        let file_path = root.join(&file_directory);
        let file = file_path.join(&name).to_string_lossy().into_owned();

        let pending = self
            .db
            .reserve_file(session_id.clone(), file_id.clone(), self.generation.clone())
            .await
            .map_err(|failure| file_error(SessionFileErrorCode::Storage, failure))?;
        if !pending {
            return Err(not_found());
        }

        let written = async {
            storage
                .create_directory(PathRequest {
                    path: directory.to_string_lossy().into_owned(),
                })
                .await?;
            storage
                .create_directory(PathRequest {
                    path: file_path.to_string_lossy().into_owned(),
                })
                .await?;
            let caller = Ctx::root().map_err(|_| FileError::Io {
                message: "file storage is unavailable".into(),
            })?;
            match content {
                ImportContent::Bytes(content) => {
                    let bytes = content.len() as u64;
                    let content = std::sync::Arc::new(std::sync::Mutex::new(content));
                    let offset = std::sync::Arc::new(std::sync::Mutex::new(0usize));
                    storage
                        .write(
                            &caller,
                            WriteRequest {
                                path: file.clone(),
                                permissions: Permissions::PrivateReadOnly,
                            },
                            move || {
                                let content = content.clone();
                                let offset = offset.clone();
                                Box::pin(async move {
                                    let content = content.lock().unwrap();
                                    let mut offset = offset.lock().unwrap();
                                    if *offset >= content.len() {
                                        return Ok(None);
                                    }
                                    let end = (*offset + 64 * 1024).min(content.len());
                                    let chunk = Bytes::new(&content[*offset..end]);
                                    *offset = end;
                                    Ok(Some(chunk))
                                })
                            },
                        )
                        .await?;
                    Ok(bytes)
                }
                ImportContent::Path(source) => Ok(storage
                    .import(
                        &caller,
                        ImportRequest {
                            path: file.clone(),
                            source: source.to_string_lossy().into_owned(),
                            max_bytes: MAX_BYTES as u64,
                            permissions: Permissions::PrivateReadOnly,
                        },
                    )
                    .await?
                    .size),
            }
        }
        .await;
        let bytes = match written {
            Ok(bytes) => bytes,
            Err(failure) => {
                self.abandon(&file_id).await;
                return Err(storage_failure(failure));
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
                path: root.join(&file_directory).join(&name),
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

    /// Makes a pending file of this generation unowned. If that fails too,
    /// the row stays pending under this generation and the next one sweeps it.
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

    /// One sweep of the control node, whose rows have a NULL node. False if
    /// it stopped early because the node's storage is unavailable or the
    /// generation is unloading; the next sweep resumes. Rows and entries it
    /// cannot remove now are kept for the next sweep.
    async fn sweep(&self) -> bool {
        let Some(storage) = self.ctx.get::<FileStorage>() else {
            return false;
        };
        let cancel = &self.stopping;
        let unowned = match self.db.claim_unowned(self.generation.clone()).await {
            Ok(unowned) => unowned,
            Err(failure) => {
                tracing::warn!(error = %failure, "Session file sweep could not read unowned files");
                return false;
            }
        };
        for file_id in unowned {
            if self
                .remove(&storage, Path::new(&file_id), cancel)
                .await
                .is_break()
            {
                return false;
            }
            let deleted = self.db.forget_unowned(file_id.clone()).await;
            if let Err(failure) = deleted {
                tracing::warn!(file_id, error = %failure, "Session file row kept for the next sweep");
            }
        }

        let directory = match storage.root_path(RootRef { root: self.root }).await {
            Ok(reply) => PathBuf::from(reply.path).join(&self.directory),
            Err(_) => return false,
        };
        let entries = match storage
            .list(PathRequest {
                path: directory.to_string_lossy().into_owned(),
            })
            .await
        {
            Ok(listing) => listing.entries,
            Err(FileError::MissingParent { .. }) => return true,
            Err(FileError::Io { ref message, .. })
                if message.contains("No such file or directory") =>
            {
                return true;
            }
            Err(failure) => {
                tracing::warn!(error = %failure, "Session file sweep could not list its directory");
                return false;
            }
        };
        let names: Vec<OsString> = entries
            .into_iter()
            .map(|entry| entry.name.into_os())
            .collect();
        let recorded = self.db.recorded_files(names.clone()).await;
        let recorded = match recorded {
            Ok(recorded) => recorded,
            Err(failure) => {
                tracing::warn!(error = %failure, "Session file sweep could not read its rows");
                return false;
            }
        };
        for (name, recorded) in names.into_iter().zip(recorded) {
            if !recorded
                && self
                    .remove(&storage, Path::new(&name), cancel)
                    .await
                    .is_break()
            {
                return false;
            }
        }
        true
    }

    /// Removes `<db>.session-files/<name>`; an absent entry counts as
    /// removed. Breaks when the sweep must stop: the node's storage closed or
    /// the generation is unloading. Other failures, such as `Locked`, keep the
    /// entry for the next sweep.
    async fn remove(
        &self,
        storage: &Arc<FileStorage>,
        name: &Path,
        _cancel: &CancellationToken,
    ) -> ControlFlow<()> {
        let base = match storage.root_path(RootRef { root: self.root }).await {
            Ok(reply) => PathBuf::from(reply.path),
            Err(_) => return ControlFlow::Break(()),
        };
        let Ok(caller) = Ctx::root() else {
            return ControlFlow::Break(());
        };
        let removed = storage
            .remove(
                &caller,
                dim_agent_capabilities::file_storage::RemoveTarget::Path {
                    path: base
                        .join(&self.directory)
                        .join(name)
                        .to_string_lossy()
                        .into_owned(),
                },
            )
            .await;
        match removed {
            Ok(()) => ControlFlow::Continue(()),
            Err(FileError::Closed { .. } | FileError::Cancelled { .. }) => ControlFlow::Break(()),
            Err(failure) => {
                tracing::warn!(entry = %name.display(), error = %failure, "Session file kept for the next sweep");
                ControlFlow::Continue(())
            }
        }
    }
}

#[async_trait::async_trait]
impl FileRecords for Arc<SqliteStorage> {
    async fn removable_outputs(&self, session: String, own: PathBuf) -> StoreResult<Vec<PathBuf>> {
        self.run_read(move |connection| {
            let mut candidates = BTreeSet::from([own]);
            let mut query = connection.prepare("SELECT path FROM session_output_owners WHERE session_id = ?1").map_err(error)?;
            for path in query.query_map([&session], |row| row.get::<_, String>(0)).map_err(error)? {
                if let Some(directory) = Path::new(&path.map_err(error)?).parent() {
                    candidates.insert(directory.to_path_buf());
                }
            }
            let mut kept = Vec::new();
            for candidate in candidates {
                let text = candidate.to_string_lossy();
                let prefix = like_prefix(&candidate, std::path::MAIN_SEPARATOR);
                let shared: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_output_owners WHERE session_id <> ?1 AND (path = ?2 OR path LIKE ?3 ESCAPE '\\'))",
                    params![session, text, prefix], |row| row.get(0),
                ).map_err(error)?;
                if !shared { kept.push(candidate); }
            }
            Ok(kept)
        }).await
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
