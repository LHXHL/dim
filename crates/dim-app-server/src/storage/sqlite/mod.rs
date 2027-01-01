use super::reclaim::Reclaimed;
use dim_agent_runtime::{AgentError, ExternalProgress, Result, panic_message};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use rutis::host::{CtxHost, ErrorKind, FiberState};
use rutis::{Ctx, Plugin};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

mod legacy_upgrade;
mod maintenance;
mod notes;
mod readers;
mod schema;
#[cfg(test)]
mod tests;
pub(super) use legacy_upgrade::*;
pub(super) use maintenance::*;
pub(crate) use maintenance::{ImportUser, ReplaceUser, UserDecision, UserWriteError};
pub use maintenance::{SqliteStoragePlugin, StorageReport, Vacuumed, vacuum_store};
#[cfg(feature = "testing")]
pub use notes::assembly_report_interval;
pub(super) use notes::*;
pub(crate) use notes::{AssemblyProgress, LaunchKeyInput, LaunchKeyRecord};
pub use readers::DatabaseLease;
pub(super) use readers::*;
pub(in crate::storage) use schema::storage as error;
pub(super) use schema::*;
pub use schema::{FORMAT, FORMAT_BEFORE_CONTENT_COMPRESSION};
pub struct SqliteStorage {
    pub(super) defaults: Mutex<std::collections::BTreeMap<String, String>>,
    pub(super) timeline_memo: Mutex<super::timeline::Memo>,
    pub(super) connection: Mutex<Option<Connection>>,
    pub(super) readers: Readers,
    admission: Mutex<Admission>,
    idle: tokio::sync::Notify,
    pub(super) path: PathBuf,
    pub(super) launch_flights: Arc<Mutex<HashMap<String, u64>>>,
    pub(super) output_root: PathBuf,
    pub(super) format: u32,
}

#[cfg(target_os = "macos")]
pub(super) fn configure_fullfsync(connection: &Connection) -> Result<()> {
    #[cfg(debug_assertions)]
    let enabled = std::env::var("DIM_TEST_DISABLE_SQLITE_FULLFSYNC").as_deref() != Ok("1");
    #[cfg(not(debug_assertions))]
    let enabled = true;
    connection
        .pragma_update(None, "fullfsync", enabled)
        .map_err(storage)
}

impl SqliteStorage {
    pub fn open(path: PathBuf) -> Result<Arc<Self>> {
        Self::open_reporting(path, None, None, None)
    }
    pub fn open_with_output_root(path: PathBuf, output_root: PathBuf) -> Result<Arc<Self>> {
        Self::open_reporting(path, None, Some(output_root), None)
    }

    pub(crate) fn launch_flights(&self) -> Arc<Mutex<HashMap<String, u64>>> {
        self.launch_flights.clone()
    }
    pub(crate) fn open_reporting(
        path: PathBuf,
        _ctx: Option<&Ctx>,
        output_root: Option<PathBuf>,
        session_postgres_store: Option<&str>,
    ) -> Result<Arc<Self>> {
        Self::open_admitting(
            path,
            output_root,
            session_postgres_store,
            super::OfflineMigration::Allow,
            || Ok(()),
            None,
            super::migrate::MigrationProgress::new(None),
        )
        .map(|(db, _)| db)
    }

    fn open_admitting(
        path: PathBuf,
        output_root: Option<PathBuf>,
        session_postgres_store: Option<&str>,
        offline_migration: super::OfflineMigration,
        admit_target: impl FnOnce() -> Result<()>,
        migration_fault: Option<fn(&str) -> Result<()>>,
        migration_progress: super::migrate::MigrationProgress,
    ) -> Result<(Arc<Self>, bool)> {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent).map_err(storage)?;
        let path = if path.exists() {
            path.canonicalize().map_err(storage)?
        } else {
            parent.canonicalize().map_err(storage)?.join(
                path.file_name()
                    .ok_or_else(|| storage("database path has no file name"))?,
            )
        };
        let admission = match try_lock_database(&path)? {
            Ok(lease) => lease,
            Err(()) => {
                let upgrade = upgrade_note(&path);
                write_startup_failure(&path, StartupFailure::Owned { upgrade });
                return Err(owned_database_error(&path, upgrade));
            }
        };
        let needs_binding = super::binding::needs_binding(&path, session_postgres_store)?;
        migration_progress.cancel().checkpoint()?;
        let prepared = match super::migrate::prepare_store_with_progress(
            &path,
            offline_migration,
            migration_fault,
            &migration_progress,
        ) {
            Ok(prepared) => prepared,
            Err(failure) => {
                return Err(storage(format!(
                    "native store at {} could not be migrated to v{FORMAT}: {failure}",
                    path.display()
                )));
            }
        };
        let migration_heartbeat = prepared.heartbeat;
        let mut migrated = prepared.migrated;
        migration_progress.cancel().checkpoint()?;
        let mut connection = Connection::open(&path).map_err(storage)?;
        let opening_progress = &migration_progress;
        opening_progress.watch(&mut connection)?;
        functions(&connection)?;
        connection.busy_handler(Some(busy)).map_err(storage)?;
        connection
            .pragma_update(None, "foreign_keys", false)
            .map_err(storage)?;
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(storage)?;
        let actual = schema(&connection)?;
        let unsupported_version = || {
            storage(format!(
                "unsupported Timeline storage format version at {}; the database was preserved. Use a compatible daemon to access it, or choose a new database path for a fresh start.",
                path.display()
            ))
        };
        if actual.is_empty() {
            for (_, sql) in SCHEMA
                .iter()
                .chain(super::text::SCHEMA)
                .chain(super::members::SCHEMA)
                .chain(super::members::INDEXES)
                .chain(WORKSPACE_GRANTS_SCHEMA)
                .chain(PLUGIN_RECORDS_SCHEMA)
                .chain(super::arrays::SCHEMA)
                .chain(super::identities::SCHEMA)
            {
                connection.execute_batch(sql).map_err(storage)?;
            }
            connection
                .execute("INSERT INTO agent_store_format VALUES (?1)", [FORMAT])
                .map_err(storage)?;
        } else if let Some(version) = {
            let markers = markers(&connection).unwrap_or_default();
            known_format(&actual, single_marker(&markers))
        } {
            let markers = markers(&connection).unwrap_or_default();
            if markers != [i64::from(version)] {
                write_startup_failure(
                    &path,
                    StartupFailure::Mismatched {
                        schema: version,
                        marker: single_marker(&markers),
                    },
                );
                return Err(unsupported_version());
            }
            if version < FORMAT {
                migrated = true;
                upgrade_additive_format_in_place(&connection, version)?;
                if known_format(&schema(&connection)?, Some(i64::from(FORMAT))) != Some(FORMAT) {
                    return Err(storage("upgraded native store has an unexpected schema"));
                }
            }
        } else {
            let marker = markers(&connection)
                .ok()
                .and_then(|markers| single_marker(&markers));
            let failure = match marker {
                Some(marker) if marker > i64::from(FORMAT) => StartupFailure::Newer { marker },
                Some(marker) if marker == 14 || marker < i64::from(MIN_FORMAT) => {
                    StartupFailure::TooOld { marker }
                }
                Some(marker) => StartupFailure::Unrecognized {
                    marker: Some(marker),
                },
                None => StartupFailure::Unrecognized { marker: None },
            };
            write_startup_failure(&path, failure);
            return Err(storage(format!(
                "unsupported SQLite schema at {}; the database was preserved. Use a compatible daemon to access it, or choose a new database path for a fresh start.",
                path.display()
            )));
        }
        {
            let _lease = migrated.then(|| migration_progress.lease(store_bytes(&path)));
            for (_, sql) in DERIVED_INDEXES {
                connection.execute_batch(sql).map_err(storage)?;
            }
        }
        if needs_binding {
            super::binding::require_empty_sessions(&connection)?;
        }
        migration_progress.cancel().checkpoint()?;
        admit_target()?;
        migration_progress.cancel().checkpoint()?;
        {
            let _lease = migrated.then(|| migration_progress.lease(store_bytes(&path)));
            connection.execute_batch("COMMIT").map_err(storage)?;
        }
        if let Some(id) = session_postgres_store.filter(|_| needs_binding) {
            super::binding::claim(&path, id)?;
        }
        {
            let _lease = migrated.then(|| migration_progress.lease(store_bytes(&path)));
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(storage)?;
        }
        migration_progress.cancel().checkpoint()?;
        {
            let _lease = migrated.then(|| migration_progress.lease(store_bytes(&path)));
            connection
                .pragma_update(None, "synchronous", "FULL")
                .map_err(storage)?;
            connection
                .pragma_update(None, "wal_autocheckpoint", 0)
                .map_err(storage)?;
            connection
                .pragma_update(None, "journal_size_limit", WAL_LIMIT_BYTES)
                .map_err(storage)?;
            connection
                .pragma_update(None, "cache_size", -WRITER_CACHE_KIB)
                .map_err(storage)?;
            connection
                .pragma_update(None, "foreign_keys", true)
                .map_err(storage)?;
            #[cfg(target_os = "macos")]
            configure_fullfsync(&connection)?;
        }
        drop(migration_heartbeat);
        let _ = std::fs::remove_file(startup_note_path(&path));
        sweep_stale_failure_notes(&path);
        opening_progress.unwatch(&mut connection)?;
        let readers = Readers::demand();
        Ok((
            Arc::new(Self {
                defaults: Mutex::default(),
                timeline_memo: Mutex::default(),
                connection: Mutex::new(Some(connection)),
                readers,
                admission: Mutex::new(Admission {
                    closed: false,
                    running: 0,
                    lease: Some(admission),
                }),
                idle: tokio::sync::Notify::new(),
                output_root: output_root.unwrap_or_else(|| {
                    path.parent()
                        .map(|directory| directory.join(super::COMMAND_OUTPUT_DIRECTORY))
                        .unwrap_or_else(|| PathBuf::from(super::COMMAND_OUTPUT_DIRECTORY))
                }),
                path,
                launch_flights: Arc::new(Mutex::new(HashMap::new())),
                format: FORMAT,
            }),
            migrated,
        ))
    }
    pub fn open_read_only(path: PathBuf) -> Result<(Arc<Self>, u32)> {
        if super::migrate::has_pending_cutover(&path)
            || path
                .canonicalize()
                .ok()
                .as_deref()
                .is_some_and(super::migrate::has_pending_cutover)
        {
            return Err(interrupted_cutover(&path));
        }
        if !path.is_file() {
            return Err(storage(format!(
                "No dimcode database at {}",
                path.display()
            )));
        }
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage)?;
        functions(&connection)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(storage)?;
        connection.execute_batch("BEGIN").map_err(storage)?;
        let unsupported = || {
            storage(format!(
                "unsupported Timeline storage format at {}; the database was not changed",
                path.display()
            ))
        };
        let stored_markers = markers(&connection).unwrap_or_default();
        let format = known_format(&schema(&connection)?, single_marker(&stored_markers))
            .ok_or_else(unsupported)?;
        if stored_markers != [i64::from(format)] {
            return Err(unsupported());
        }
        Ok((
            Arc::new(Self {
                defaults: Mutex::default(),
                timeline_memo: Mutex::default(),
                connection: Mutex::new(Some(connection)),
                readers: Readers::none(),
                admission: Mutex::new(Admission {
                    closed: false,
                    running: 0,
                    lease: None,
                }),
                idle: tokio::sync::Notify::new(),
                output_root: path
                    .parent()
                    .map(|directory| directory.join(super::COMMAND_OUTPUT_DIRECTORY))
                    .unwrap_or_else(|| PathBuf::from(super::COMMAND_OUTPUT_DIRECTORY)),
                path,
                launch_flights: Arc::new(Mutex::new(HashMap::new())),
                format,
            }),
            format,
        ))
    }
    pub(crate) async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run_connection(false, operation).await
    }
    pub(crate) async fn run_read<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run_connection(true, operation).await
    }
    async fn run_connection<T: Send + 'static>(
        self: &Arc<Self>,
        read_only: bool,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let admitted = self.admit()?;
        let queued =
            tracing::enabled!(target: "dim_app_server::startup_timing", tracing::Level::TRACE)
                .then(Instant::now);
        tokio::task::spawn_blocking(move || {
            let started = queued.map(|_| Instant::now());
            let mut acquired = None;
            let mut held_us = None;
            let run = |connection: &mut Connection| {
                acquired = started.map(|_| Instant::now());
                let result = guarded(connection, operation);
                if let Some(acquired) = acquired {
                    held_us = Some(acquired.elapsed().as_micros());
                }
                result
            };
            let (access, result) = if read_only && admitted.0.readers.demand {
                ("read", admitted.0.readers.run(&admitted.0.path, run))
            } else {
                let mut guard = admitted
                    .0
                    .connection
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let connection = guard
                    .as_mut()
                    .ok_or_else(|| storage("SQLite storage is closed"))?;
                (
                    if read_only { "read_export" } else { "write" },
                    run(connection),
                )
            };
            if let (Some(queued), Some(started), Some(acquired)) = (queued, started, acquired) {
                tracing::trace!(target: "dim_app_server::startup_timing", parent: None,
                    access, queue_us = (started - queued).as_micros(),
                    acquire_us = (acquired - started).as_micros(),
                    hold_us = held_us.unwrap_or_else(|| acquired.elapsed().as_micros()),
                    "sqlite.connection"
                );
            }
            result
        })
        .await
        .map_err(storage)?
    }
    #[cfg(feature = "testing")]
    pub fn reader_connections(&self) -> usize {
        self.readers.live()
    }
    fn admit(self: &Arc<Self>) -> Result<Operation> {
        let mut admission = self.admission.lock().unwrap();
        if admission.closed {
            return Err(storage("SQLite storage is closed"));
        }
        admission.running += 1;
        Ok(Operation(self.clone()))
    }
    pub(crate) async fn launch_key(
        self: &Arc<Self>,
        lookup: super::LaunchKeyLookup,
    ) -> Result<Option<LaunchKeyRecord>> {
        self.run_read(move |connection| {
            let (query, id) = match lookup {
                super::LaunchKeyLookup::Launch(id) => (
                    "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms \
                     FROM session_launch_keys WHERE launch_id=?1",
                    id,
                ),
                super::LaunchKeyLookup::PublishedSession(id) => (
                    "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms \
                     FROM session_launch_keys WHERE session_id=?1 AND published=1",
                    id,
                ),
            };
            connection
                .query_row(
                    query,
                    [id],
                    |row| {
                        Ok(LaunchKeyRecord {
                            launch_id: row.get(0)?,
                            fingerprint: row.get(1)?,
                            session_id: row.get(2)?,
                            policy: row.get(3)?,
                            worktree: row.get(4)?,
                            published: row.get(5)?,
                            created_at_ms: row.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(storage)
        })
        .await
    }

    pub(crate) async fn reserve_launch_key(
        self: &Arc<Self>,
        launch_id: String,
        fingerprint: String,
        now_ms: i64,
    ) -> Result<Option<LaunchKeyRecord>> {
        self.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(storage)?;
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO session_launch_keys \
                     (launch_id, fingerprint, session_id, policy, worktree, created_at_ms) \
                     VALUES (?1, ?2, NULL, NULL, NULL, ?3)",
                    rusqlite::params![launch_id, fingerprint, now_ms],
                )
                .map_err(storage)?;
            let row = if inserted == 0 {
                tx.query_row(
                    "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms \
                     FROM session_launch_keys WHERE launch_id=?1",
                    [&launch_id],
                    |row| {
                        Ok(LaunchKeyRecord {
                            launch_id: row.get(0)?,
                            fingerprint: row.get(1)?,
                            session_id: row.get(2)?,
                            policy: row.get(3)?,
                            worktree: row.get(4)?,
                            published: row.get(5)?,
                            created_at_ms: row.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(storage)?
            } else {
                None
            };
            tx.commit().map_err(storage)?;
            Ok(row)
        })
        .await
    }

    pub(crate) async fn reclaim_launch_key(
        self: &Arc<Self>,
        launch_id: String,
        fingerprint: String,
        expected_created_at_ms: i64,
        now_ms: i64,
        lease_ms: i64,
    ) -> Result<Option<LaunchKeyRecord>> {
        self.run(move |connection| {
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(storage)?;
            tx.execute(
                "DELETE FROM session_launch_keys WHERE launch_id=?1 AND session_id IS NULL \
                 AND fingerprint=?2 AND created_at_ms=?3 AND created_at_ms<?4",
                rusqlite::params![
                    launch_id,
                    fingerprint,
                    expected_created_at_ms,
                    now_ms.saturating_sub(lease_ms)
                ],
            )
            .map_err(storage)?;
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO session_launch_keys \
                     (launch_id, fingerprint, session_id, policy, worktree, created_at_ms) \
                     VALUES (?1, ?2, NULL, NULL, NULL, ?3)",
                    rusqlite::params![launch_id, fingerprint, now_ms],
                )
                .map_err(storage)?;
            let row = if inserted == 0 {
                tx.query_row(
                    "SELECT launch_id, fingerprint, session_id, policy, worktree, published, created_at_ms \
                     FROM session_launch_keys WHERE launch_id=?1",
                    [&launch_id],
                    |row| {
                        Ok(LaunchKeyRecord {
                            launch_id: row.get(0)?,
                            fingerprint: row.get(1)?,
                            session_id: row.get(2)?,
                            policy: row.get(3)?,
                            worktree: row.get(4)?,
                            published: row.get(5)?,
                            created_at_ms: row.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(storage)?
            } else {
                None
            };
            tx.commit().map_err(storage)?;
            Ok(row)
        })
        .await
    }

    pub(crate) async fn delete_launch_key(
        self: &Arc<Self>,
        launch_id: String,
        session_id: String,
        created_at_ms: i64,
    ) -> Result<()> {
        self.run(move |connection| {
            connection
                .execute(
                    "DELETE FROM session_launch_keys WHERE launch_id=?1 AND session_id=?2 \
                     AND created_at_ms=?3 AND published=0",
                    rusqlite::params![launch_id, session_id, created_at_ms],
                )
                .map_err(storage)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn set_launch_published(
        self: &Arc<Self>,
        launch_id: String,
        session_id: String,
    ) -> Result<()> {
        self.run(move |connection| {
            let changed = connection
                .execute(
                    "UPDATE session_launch_keys SET published=1 WHERE launch_id=?1 AND session_id=?2",
                    rusqlite::params![launch_id, session_id],
                )
                .map_err(storage)?;
            if changed != 1 {
                return Err(AgentError::PublicationUnknown(
                    "the launch mapping was discarded before publication".into(),
                ));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn release_launch_key(
        self: &Arc<Self>,
        launch_id: String,
        reserved_at_ms: i64,
    ) -> Result<()> {
        self.run(move |connection| {
            connection
                .execute(
                    "DELETE FROM session_launch_keys WHERE launch_id=?1 AND session_id IS NULL \
                     AND created_at_ms=?2",
                    rusqlite::params![launch_id, reserved_at_ms],
                )
                .map_err(storage)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn run_copy<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let admitted = self.admit()?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            let mut connection = Connection::open(&path).map_err(storage)?;
            connection.busy_handler(Some(busy)).map_err(storage)?;
            connection
                .pragma_update(None, "wal_autocheckpoint", 0)
                .map_err(storage)?;
            connection
                .pragma_update(None, "journal_size_limit", WAL_LIMIT_BYTES)
                .map_err(storage)?;
            connection
                .pragma_update(None, "cache_size", -WRITER_CACHE_KIB)
                .map_err(storage)?;
            connection
                .pragma_update(None, "foreign_keys", false)
                .map_err(storage)?;
            #[cfg(target_os = "macos")]
            configure_fullfsync(&connection)?;
            let result = catch_unwind(AssertUnwindSafe(|| operation(&mut connection)));
            outcome(&connection, result)
        })
        .await
        .map_err(storage)?
    }
    pub(crate) async fn run_read_cancellable<T: Send + 'static>(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run_read(move |connection| {
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled("storage read".into()));
            }
            let interrupt = cancel.clone();
            connection
                .progress_handler(1000, Some(move || interrupt.is_cancelled()))
                .map_err(storage)?;
            let result = catch_unwind(AssertUnwindSafe(|| operation(connection)));
            connection
                .progress_handler(0, None::<fn() -> bool>)
                .map_err(storage)?;
            match result {
                Err(panic) => std::panic::resume_unwind(panic),
                Ok(_) if cancel.is_cancelled() => Err(AgentError::Cancelled("storage read".into())),
                Ok(result) => result,
            }
        })
        .await
    }

    pub(super) fn checkpoint(&self) {
        if self.wal_bytes() < CHECKPOINT_BYTES {
            return;
        }
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(connection) = guard.as_mut() else {
            return;
        };
        if let Err(error) = connection.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(())) {
            tracing::error!(db_path = %self.path.display(), phase = "checkpoint", pid = std::process::id(), %error, "storage.transaction");
        }
    }
    fn wal_bytes(&self) -> u64 {
        file_bytes(&wal_path(&self.path))
    }

    pub async fn storage_report(self: &Arc<Self>) -> Result<StorageReport> {
        let (page_size, free_pages) = self
            .run_read(|connection| {
                let page_size: i64 = connection
                    .query_row("PRAGMA page_size", [], |row| row.get(0))
                    .map_err(storage)?;
                let free_pages: i64 = connection
                    .query_row("PRAGMA freelist_count", [], |row| row.get(0))
                    .map_err(storage)?;
                Ok((page_size, free_pages))
            })
            .await?;
        Ok(StorageReport {
            database_bytes: file_bytes(&self.path),
            wal_bytes: self.wal_bytes(),
            reclaimable_bytes: u64::try_from(page_size)
                .unwrap_or(0)
                .saturating_mul(u64::try_from(free_pages).unwrap_or(0)),
        })
    }

    fn close_blocking(&self) -> Result<()> {
        self.admission.lock().unwrap().closed = true;
        let mut readers = self
            .readers
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while let Some(connection) = readers.idle.pop() {
            if let Err((connection, failure)) = connection.close() {
                readers.idle.push(connection);
                return Err(storage(failure));
            }
            readers.open -= 1;
        }
        drop(readers);
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(connection) = guard.take() {
            if let Ok(false) = connection.is_readonly("main")
                && let Err(error) =
                    connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            {
                tracing::error!(db_path = %self.path.display(), phase = "close", pid = std::process::id(), %error, "storage.transaction");
            }
            if let Err((connection, failure)) = connection.close() {
                *guard = Some(connection);
                return Err(storage(failure));
            }
        }
        let mut admission = self.admission.lock().unwrap();
        if let Some(lease) = &admission.lease {
            lease.0.unlock().map_err(storage)?;
        }
        admission.lease.take();
        Ok(())
    }

    pub async fn close(self: &Arc<Self>) -> Result<()> {
        self.admission.lock().unwrap().closed = true;
        let db = self.clone();
        tokio::spawn(async move {
            loop {
                let idle = db.idle.notified();
                tokio::pin!(idle);
                idle.as_mut().enable();
                if db.admission.lock().unwrap().running == 0 {
                    break;
                }
                idle.await;
            }
            tokio::task::spawn_blocking(move || db.close_blocking())
                .await
                .map_err(storage)?
        })
        .await
        .map_err(storage)?
    }
}

fn guarded<T>(
    connection: &mut Connection,
    operation: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    let result = catch_unwind(AssertUnwindSafe(|| operation(connection)));
    outcome(connection, result)
}
fn outcome<T>(connection: &Connection, result: std::thread::Result<Result<T>>) -> Result<T> {
    match result {
        Ok(result) => result,
        Err(panic) => {
            let failure = storage(format!(
                "SQLite operation panicked: {}",
                panic_message(panic)
            ));
            if !connection.is_autocommit()
                && let Err(cleanup) = connection.execute_batch("ROLLBACK")
            {
                return Err(failure.with_cleanup(storage(cleanup)));
            }
            Err(failure)
        }
    }
}
