#[cfg(test)]
use super::tests::{BeforeAdmitHook, BeforeProvideHook};
use super::*;

#[derive(Debug)]
pub struct Vacuumed {
    pub before: u64,
    pub after: u64,
    pub reclaimed: Reclaimed,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub database_bytes: u64,
    pub wal_bytes: u64,
    pub reclaimable_bytes: u64,
}

const MIN_BACKUP_FORMAT: u32 = 15;

pub(in crate::storage) fn is_restorable_backup_format(format: u32) -> bool {
    (MIN_BACKUP_FORMAT..=FORMAT).contains(&format)
}

pub(in crate::storage) fn validate_backup_schema(connection: &Connection) -> Result<()> {
    if known_format(&schema(connection)?, Some(i64::from(FORMAT))) != Some(FORMAT)
        || markers(connection)? != [i64::from(FORMAT)]
    {
        return Err(storage("Backup requires the current native storage schema"));
    }
    Ok(())
}

pub(in crate::storage) fn validate_restore_schema(
    connection: &Connection,
    expected_format: u32,
) -> Result<()> {
    if !is_restorable_backup_format(expected_format) {
        return Err(storage("Unsupported file backup format"));
    }
    if markers(connection)? != [i64::from(expected_format)]
        || known_format(&schema(connection)?, Some(i64::from(expected_format)))
            != Some(expected_format)
    {
        return Err(storage(
            "Backup database format does not match archive manifest",
        ));
    }
    Ok(())
}

pub(in crate::storage) fn is_current_format(connection: &Connection) -> Result<bool> {
    Ok(
        known_format(&schema(connection)?, Some(i64::from(FORMAT))) == Some(FORMAT)
            && markers(connection)? == [i64::from(FORMAT)],
    )
}

pub fn vacuum_store(path: PathBuf) -> Result<Vacuumed> {
    if !path.is_file() {
        return Err(storage(format!(
            "No dimcode database at {}",
            path.display()
        )));
    }
    let path = path.canonicalize().map_err(storage)?;
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let admission = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(storage)?;
    admission.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => owned_database_error(&path, upgrade_note(&path)),
        std::fs::TryLockError::Error(error) => storage(error),
    })?;
    let _lease = DatabaseLease(admission);
    if super::super::migrate::has_pending_cutover(&path) {
        return Err(storage(format!(
            "native store at {} has an interrupted offline migration cutover; run `dimcode daemon migrate` to complete recovery",
            path.display()
        )));
    }
    super::super::binding::needs_binding(&path, None)?;
    let mut connection = Connection::open(&path).map_err(storage)?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(storage)?;
    let unsupported = || {
        storage(format!(
            "unsupported Timeline storage format at {}; the database was not changed",
            path.display()
        ))
    };
    if known_format(&schema(&connection)?, Some(i64::from(FORMAT))) != Some(FORMAT)
        || markers(&connection)? != [i64::from(FORMAT)]
    {
        return Err(unsupported());
    }
    let before = store_bytes(&path);
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .map_err(storage)?;
    let reclaimed = super::super::reclaim::obsolete_content(&mut connection)?;
    connection.execute_batch("VACUUM").map_err(storage)?;
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .map_err(storage)?;
    connection
        .close()
        .map_err(|(_, failure)| storage(failure))?;
    Ok(Vacuumed {
        before,
        after: store_bytes(&path),
        reclaimed,
    })
}

pub(in crate::storage) fn wal_path(path: &Path) -> PathBuf {
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    PathBuf::from(wal)
}

pub(super) fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

pub(in crate::storage) fn store_bytes(path: &Path) -> u64 {
    file_bytes(path) + file_bytes(&wal_path(path))
}

#[derive(Serialize)]
pub(crate) struct UserDocument {
    pub(crate) version: i64,
    pub(crate) document: String,
}

impl UserDocument {
    fn read(connection: &Connection, source: &str) -> Result<Option<Self>> {
        connection
            .query_row(
                "SELECT version, document FROM settings_documents WHERE source = ?1",
                [format!("user/{source}")],
                |row| {
                    Ok(Self {
                        version: row.get(0)?,
                        document: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(storage)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportUser {
    pub(crate) source: String,
    pub(crate) document: String,
    pub(crate) imported_revision: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReplaceUser {
    pub(crate) source: String,
    pub(crate) expected_version: i64,
    pub(crate) decision: UserDecision,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum UserDecision {
    Write { document: String },
    Reject { field: String },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum UserWriteError {
    #[error("persisted settings source is missing")]
    Missing,
    #[error("settings revision conflict")]
    Conflict,
    #[error("settings revision overflow")]
    Overflow,
    #[error("settings field {0} is changed only by the user")]
    Rejected(String),
}

fn check_user_write(cancel: &CancellationToken, closing: &CancellationToken) -> Result<()> {
    if closing.is_cancelled() {
        return Err(AgentError::Closed("settings caller".into()));
    }
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled("settings write".into()));
    }
    Ok(())
}

impl SqliteStorage {
    pub(crate) async fn read_user(
        self: &Arc<Self>,
        source: String,
    ) -> Result<Option<UserDocument>> {
        self.run_read(move |connection| UserDocument::read(connection, &source))
            .await
    }

    pub(crate) async fn import_user_if_absent(
        self: &Arc<Self>,
        request: ImportUser,
        cancel: CancellationToken,
        closing: CancellationToken,
    ) -> Result<UserDocument> {
        self.run(move |connection| {
            check_user_write(&cancel, &closing)?;
            let tx = connection.transaction().map_err(storage)?;
            tx.execute(
                "INSERT INTO settings_documents(source, version, document, imported_revision) VALUES (?1, 1, ?2, ?3) ON CONFLICT(source) DO NOTHING",
                rusqlite::params![format!("user/{}", request.source), request.document, request.imported_revision],
            ).map_err(storage)?;
            let row = UserDocument::read(&tx, &request.source)?.ok_or_else(|| storage("missing imported settings row"))?;
            tx.commit().map_err(storage)?;
            Ok(row)
        }).await
    }

    pub(crate) async fn replace_user(
        self: &Arc<Self>,
        request: ReplaceUser,
        cancel: CancellationToken,
        closing: CancellationToken,
    ) -> Result<std::result::Result<i64, UserWriteError>> {
        self.run(move |connection| {
            check_user_write(&cancel, &closing)?;
            let tx = connection.transaction().map_err(storage)?;
            let key = format!("user/{}", request.source);
            let version: Option<i64> = tx
                .query_row(
                    "SELECT version FROM settings_documents WHERE source = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage)?;
            let Some(version) = version else {
                return Ok(Err(UserWriteError::Missing));
            };
            if version != request.expected_version {
                return Ok(Err(UserWriteError::Conflict));
            }
            let document = match request.decision {
                UserDecision::Write { document } => document,
                UserDecision::Reject { field } => return Ok(Err(UserWriteError::Rejected(field))),
            };
            let Some(version) = version.checked_add(1) else {
                return Ok(Err(UserWriteError::Overflow));
            };
            tx.execute(
                "UPDATE settings_documents SET version = ?1, document = ?2 WHERE source = ?3",
                rusqlite::params![version, document, key],
            )
            .map_err(storage)?;
            tx.commit().map_err(storage)?;
            Ok(Ok(version))
        })
        .await
    }
}

pub(super) const SHUTDOWN_OBSERVE_INTERVAL: Duration = Duration::from_millis(50);
pub(super) const OPEN_CANCEL_JOIN_BUDGET: Duration = Duration::from_secs(10);

pub(super) async fn shutdown_observed(ctx: &Ctx) {
    let cancelled = ctx.cancelled();
    tokio::pin!(cancelled);
    loop {
        if ctx.is_shutting_down() {
            return;
        }
        tokio::select! {
            () = &mut cancelled => return,
            () = tokio::time::sleep(SHUTDOWN_OBSERVE_INTERVAL) => {}
        }
    }
}

pub(super) fn open_failed(error: impl std::fmt::Display) -> rutis::Error {
    rutis::Error::from(ErrorKind::PluginFailed(error.to_string().into()))
}

pub(super) async fn close_storage_within_budget(
    db_path: &Path,
    db: Arc<SqliteStorage>,
    budget: Duration,
) -> std::result::Result<(), rutis::Error> {
    let (closed, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let result = db.close_blocking();
        let _ = closed.send(result);
    });
    match tokio::time::timeout(budget, rx).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => Err(open_failed(error)),
        Ok(Err(_)) => Err(open_failed(
            "the store close ended without reporting a result",
        )),
        Err(_) => {
            let message = format!(
                "the store close kept the database locked past the {budget:?} cancellation budget",
            );
            tracing::error!(db_path = %db_path.display(), "{message}");
            Err(open_failed(message))
        }
    }
}

pub struct SqliteStoragePlugin {
    path: PathBuf,
    session_postgres_store: Option<Arc<super::super::PostgresStorage>>,
    output_root: Option<PathBuf>,
    offline_migration: super::super::OfflineMigration,
    assembly: Option<Arc<AssemblyProgress>>,
    startup_progress: Option<ExternalProgress>,
    pub(super) migration_fault: Option<fn(&str) -> Result<()>>,
}
impl SqliteStoragePlugin {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            session_postgres_store: None,
            output_root: None,
            offline_migration: super::super::OfflineMigration::Allow,
            assembly: None,
            startup_progress: None,
            migration_fault: None,
        }
    }
    #[cfg(feature = "testing")]
    pub(crate) fn with_testing_migration_fault(
        mut self,
        migration_fault: Option<fn(&str) -> Result<()>>,
    ) -> Self {
        self.migration_fault = migration_fault;
        self
    }
    pub(crate) fn with_offline_migration(
        mut self,
        offline_migration: super::super::OfflineMigration,
    ) -> Self {
        self.offline_migration = offline_migration;
        self
    }
    pub(crate) fn with_session_postgres_store(
        mut self,
        store: Arc<super::super::PostgresStorage>,
    ) -> Self {
        self.session_postgres_store = Some(store);
        self
    }
    pub fn with_output_root(mut self, output_root: PathBuf) -> Self {
        self.output_root = Some(output_root);
        self
    }
    pub(crate) fn with_assembly_progress(mut self, assembly: Arc<AssemblyProgress>) -> Self {
        self.assembly = Some(assembly);
        self
    }
    pub(crate) fn with_startup_progress(mut self, startup_progress: ExternalProgress) -> Self {
        self.startup_progress = Some(startup_progress);
        self
    }

    pub(super) async fn apply_with_close_budget(
        &self,
        ctx: &Ctx,
        close_budget: Duration,
        #[cfg(test)] before_admit: Option<BeforeAdmitHook>,
        #[cfg(test)] before_provide: Option<BeforeProvideHook>,
    ) -> rutis::Result {
        let path = self.path.clone();
        let output_root = self.output_root.clone();
        let session_postgres_store = self.session_postgres_store.clone();
        let offline_migration = self.offline_migration;
        let startup_progress = self.startup_progress.clone();
        let migration_fault = self.migration_fault;
        let runtime = tokio::runtime::Handle::current();
        let migration_progress = super::super::migrate::MigrationProgress::new(startup_progress);
        let thread_progress = migration_progress.clone();
        let (opened, mut rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let pg = session_postgres_store.as_deref();
            let result = SqliteStorage::open_admitting(
                path,
                output_root,
                pg.map(super::super::PostgresStorage::store_id),
                offline_migration,
                || {
                    #[cfg(test)]
                    if let Some(before_admit) = before_admit {
                        before_admit();
                    }
                    match pg {
                        Some(pg) => runtime.block_on(pg.admit()),
                        None => Ok(()),
                    }
                },
                migration_fault,
                thread_progress.clone(),
            );
            let result = match result {
                Ok((db, _)) if thread_progress.cancel().is_cancelled() => {
                    let _ = db.close_blocking();
                    Err(storage("the store open was cancelled during shutdown"))
                }
                other => other,
            };
            if let Err(Ok((db, _))) = opened.send(result) {
                let _ = db.close_blocking();
            }
        });
        struct CancelOnDrop {
            cancel: super::super::migrate::MigrationCancel,
            armed: bool,
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    self.cancel.cancel();
                }
            }
        }
        let mut cancel_guard = CancelOnDrop {
            cancel: migration_progress.cancel().clone(),
            armed: true,
        };
        let (db, migrated) = tokio::select! {
            biased;
            () = shutdown_observed(ctx) => {
                cancel_guard.armed = false;
                migration_progress.cancel().cancel();
                let cancel_deadline = tokio::time::Instant::now() + close_budget;
                match tokio::time::timeout_at(cancel_deadline, &mut rx).await {
                    Ok(Ok(Ok((db, _)))) => {
                        let remaining =
                            cancel_deadline.saturating_duration_since(tokio::time::Instant::now());
                        close_storage_within_budget(&self.path, db, remaining).await?;
                        return Err(open_failed(
                            "the store open was cancelled during shutdown",
                        ));
                    }
                    Ok(Ok(Err(error))) => {
                        return Err(open_failed(error));
                    }
                    Ok(Err(_)) => {
                        return Err(open_failed(
                            "the store open ended without reporting a result",
                        ));
                    }
                    Err(_) => {
                        let cutover_note = if migration_progress.is_cutover_pending() {
                            "; the next startup recovers through the cutover journal"
                        } else {
                            ""
                        };
                        let message = format!(
                            "the store open kept the database locked past the {close_budget:?} cancellation budget{cutover_note}",
                        );
                        tracing::error!(db_path = %self.path.display(), "{message}");
                        return Err(open_failed(message));
                    }
                }
            }
            opened = &mut rx => {
                cancel_guard.armed = false;
                opened
                    .map_err(|_| open_failed("the store open ended without reporting a result"))?
                    .map_err(open_failed)?
            }
        };
        let instance = ctx.instance();
        let loading_view = ctx
            .diagnostics()
            .plugins
            .into_iter()
            .find(|plugin| plugin.instance == instance)
            .and_then(|plugin| ctx.view(plugin.id))
            .and_then(|view| {
                let (seq, snapshot) = view.sequenced_state();
                (snapshot.state == FiberState::Loading).then_some((view, snapshot.generation, seq))
            });
        let close_path = self.path.clone();
        let owned = db.clone();
        if let Err(error) = ctx.effect(move || async move {
            let activated = loading_view.is_some_and(|(view, generation, loading_seq)| {
                let (seq, snapshot) = view.sequenced_state();
                snapshot.generation == generation && seq >= loading_seq.saturating_add(2)
            });
            if activated {
                owned.close().await.map_err(Into::into)
            } else {
                close_storage_within_budget(&close_path, owned, close_budget).await
            }
        }) {
            close_storage_within_budget(&self.path, db, close_budget).await?;
            return Err(error);
        }
        #[cfg(test)]
        if let Some(before_provide) = before_provide {
            before_provide(&db);
        }
        ctx.provide_as::<SqliteStorage>(db)?;
        if ctx.is_shutting_down() {
            return Err(open_failed("the store open was cancelled during shutdown"));
        }
        if let Some(assembly) = &self.assembly {
            assembly.store_opened(migrated);
        }
        Ok(())
    }
}
impl Plugin for SqliteStoragePlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "SqliteStorage"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        self.apply_with_close_budget(
            ctx,
            OPEN_CANCEL_JOIN_BUDGET,
            #[cfg(test)]
            None,
            #[cfg(test)]
            None,
        )
        .await
    }
}
