use super::*;
use crate::storage::{SessionStore, SqliteTimelineStore};
use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_capabilities::host_platform::{HostFacts, HostPlatform, ShellStatus, testing};
use dim_agent_runtime::{SessionConfig, TimelineStore};
use rutis::host::CtxHost;
use std::path::PathBuf;
use tokio::sync::Semaphore;

mod postgres_import;

type Hook = Box<dyn FnOnce() + Send>;
static BEFORE_COMMIT: Mutex<Vec<(String, Hook)>> = Mutex::new(Vec::new());

pub(super) fn before_commit(session_id: &str) {
    let hook = {
        let mut hooks = BEFORE_COMMIT.lock().unwrap();
        let index = hooks.iter().position(|(hooked, _)| hooked == session_id);
        index.map(|index| hooks.swap_remove(index).1)
    };
    if let Some(hook) = hook {
        hook();
    }
}
fn on_commit(session_id: &str, hook: impl FnOnce() + Send + 'static) {
    BEFORE_COMMIT
        .lock()
        .unwrap()
        .push((session_id.into(), Box::new(hook)));
}

static STOP_AFTER_OUTPUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

type OutputPause = (String, Arc<Semaphore>, Arc<Semaphore>);
static PAUSE_AFTER_OUTPUT: Mutex<Vec<OutputPause>> = Mutex::new(Vec::new());

fn pause_after_output_removal(session_id: &str) -> (Arc<Semaphore>, Arc<Semaphore>) {
    let reached = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    PAUSE_AFTER_OUTPUT
        .lock()
        .unwrap()
        .push((session_id.into(), reached.clone(), release.clone()));
    (reached, release)
}

pub(super) async fn after_output_removal(session_id: &str) -> dim_agent_runtime::Result<()> {
    let stopped = {
        let mut stops = STOP_AFTER_OUTPUT.lock().unwrap();
        stops
            .iter()
            .position(|stopped| stopped == session_id)
            .map(|index| stops.swap_remove(index))
    };
    if stopped.is_some() {
        return Err(error("stopped after the output removal"));
    }
    let paused = {
        let mut pauses = PAUSE_AFTER_OUTPUT.lock().unwrap();
        pauses
            .iter()
            .position(|(paused, _, _)| paused == session_id)
            .map(|index| pauses.swap_remove(index))
    };
    if let Some((_, reached, release)) = paused {
        reached.add_permits(1);
        let _released = release
            .acquire()
            .await
            .map_err(|_| error("the test released no delete"))?;
    }
    Ok(())
}

struct Fixture {
    home: PathBuf,
    root: Ctx,
    db: Arc<SqliteStorage>,
    timeline: Arc<SqliteTimelineStore>,
    files: Files,
}
impl Fixture {
    async fn new() -> Self {
        let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/session-files-unit")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let root = Ctx::root().unwrap();
        (&root.plugin(FileStoragePlugin::new(vec![home.clone()])))
            .await
            .unwrap();
        let db = SqliteStorage::open(home.join("dimcode.sqlite")).unwrap();
        let timeline = SqliteTimelineStore::new(db.clone());
        let files = Files::new(db.clone(), root.clone(), 0, Arc::new(Notify::new()));
        Self {
            home,
            root,
            db,
            timeline,
            files,
        }
    }
    async fn session(&self, id: &str) {
        self.timeline
            .create_session(id, &SessionConfig::default())
            .await
            .unwrap();
    }
    async fn put(
        &self,
        session: &str,
        cancel: CancellationToken,
    ) -> Result<StoredSessionFile, SessionFileErrorCode> {
        self.files
            .put(
                session.into(),
                "paste.txt".into(),
                b"pasted".to_vec(),
                cancel,
            )
            .await
            .map_err(|failure| failure.code)
    }
    fn connection(&self) -> Connection {
        Connection::open(self.home.join("dimcode.sqlite")).unwrap()
    }
    fn rows(&self) -> Vec<String> {
        self.connection()
            .prepare("SELECT file_id || '|' || ifnull(writer, '-') || '|' || (SELECT count(*) FROM session_file_owners o WHERE o.file_id = f.file_id) FROM session_files f ORDER BY file_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
    fn entries(&self) -> Vec<String> {
        let directory = self.home.join("dimcode.sqlite.session-files");
        let mut entries: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with(".dim-file-storage-"))
            .collect();
        entries.sort();
        entries
    }
    async fn close(self) {
        self.files.close().await;
        self.timeline.close().await.unwrap();
        self.db.close().await.unwrap();
        self.root.shutdown().await.unwrap();
        std::fs::remove_dir_all(self.home).unwrap();
    }
}

#[tokio::test]
async fn a_fork_shares_files_until_their_last_owner_is_released() {
    let fixture = Fixture::new().await;
    fixture.session("source").await;
    fixture.session("fork").await;
    let stored = fixture
        .put("source", CancellationToken::new())
        .await
        .unwrap();
    let identity = |path: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(path).unwrap();
            (metadata.dev(), metadata.ino())
        }
        #[cfg(not(unix))]
        {
            std::fs::metadata(path).unwrap().len()
        }
    };
    let before = identity(&stored.path);
    fixture
        .db
        .run(|connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(error)?;
            share(&tx, "source", "fork").map_err(error)?;
            tx.commit().map_err(error)
        })
        .await
        .unwrap();
    assert_eq!(fixture.rows(), [format!("{}|-|2", stored.file_id)]);

    fixture.timeline.rollback_session("source").await.unwrap();
    assert!(fixture.files.sweep().await);
    assert_eq!(fixture.rows(), [format!("{}|-|1", stored.file_id)]);
    assert_eq!(identity(&stored.path), before);
    assert_eq!(std::fs::read(&stored.path).unwrap(), b"pasted");
    assert_eq!(fixture.entries(), std::slice::from_ref(&stored.file_id));

    fixture.timeline.rollback_session("fork").await.unwrap();
    assert_eq!(fixture.rows(), [format!("{}|-|0", stored.file_id)]);
    assert!(fixture.files.sweep().await);
    assert!(fixture.rows().is_empty());
    assert!(fixture.entries().is_empty());
    fixture.close().await;
}

#[tokio::test]
async fn puts_ended_before_txn_2_are_abandoned_and_swept() {
    let fixture = Fixture::new().await;
    let database = fixture.home.join("dimcode.sqlite");

    fixture.session("put-deleted").await;
    on_commit("put-deleted", {
        let database = database.clone();
        move || {
            let connection = Connection::open(database).unwrap();
            for table in ["session_catalog", "timeline_branches", "agent_sessions"] {
                connection
                    .execute(
                        &format!("DELETE FROM {table} WHERE session_id = 'put-deleted'"),
                        [],
                    )
                    .unwrap();
            }
        }
    });
    assert_eq!(
        fixture.put("put-deleted", CancellationToken::new()).await,
        Err(SessionFileErrorCode::NotFound)
    );

    fixture.session("cancelled").await;
    let cancel = CancellationToken::new();
    on_commit("cancelled", {
        let cancel = cancel.clone();
        move || cancel.cancel()
    });
    assert_eq!(
        fixture.put("cancelled", cancel).await,
        Err(SessionFileErrorCode::Cancelled)
    );

    fixture.session("claimed").await;
    on_commit("claimed", move || {
        Connection::open(database)
            .unwrap()
            .execute(
                "UPDATE session_files SET writer = NULL WHERE writer IS NOT NULL",
                [],
            )
            .unwrap();
    });
    assert_eq!(
        fixture.put("claimed", CancellationToken::new()).await,
        Err(SessionFileErrorCode::Cancelled)
    );

    let rows = fixture.rows();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.ends_with("|-|0")), "{rows:?}");
    assert_eq!(fixture.entries().len(), 3);
    for entry in fixture.entries() {
        let written = fixture
            .home
            .join("dimcode.sqlite.session-files")
            .join(entry)
            .join("paste.txt");
        assert_eq!(std::fs::read(written).unwrap(), b"pasted");
    }
    assert!(fixture.files.sweep().await);
    assert!(fixture.rows().is_empty());
    assert!(fixture.entries().is_empty());
    fixture.close().await;
}

#[tokio::test]
async fn an_interrupted_delete_converges_on_retry_and_the_next_sweep() {
    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    let output = |id: &str| fixture.home.join("command-output").join(id);
    fixture.session("deleted").await;
    fixture.session("kept").await;
    let stored = fixture
        .put("deleted", CancellationToken::new())
        .await
        .unwrap();
    std::fs::create_dir_all(output("deleted").join("nested")).unwrap();
    std::fs::write(output("deleted").join("nested/exec.log"), b"output").unwrap();
    std::fs::create_dir_all(output("kept")).unwrap();
    let sessions = || {
        fixture
            .connection()
            .prepare("SELECT session_id FROM agent_sessions UNION ALL SELECT session_id FROM timeline_branches ORDER BY 1")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };

    STOP_AFTER_OUTPUT.lock().unwrap().push("deleted".into());
    assert!(store.delete_session("deleted").await.is_err());
    assert_eq!(sessions(), ["deleted", "deleted", "kept", "kept"]);
    assert_eq!(fixture.rows(), [format!("{}|-|1", stored.file_id)]);
    assert!(!output("deleted").exists());
    fixture
        .timeline
        .branches("deleted")
        .await
        .expect("the Session still loads without its output");

    assert!(store.delete_session("deleted").await.unwrap());
    assert_eq!(sessions(), ["kept", "kept"]);
    assert_eq!(fixture.rows(), [format!("{}|-|0", stored.file_id)]);
    assert_eq!(fixture.entries(), std::slice::from_ref(&stored.file_id));
    assert!(output("kept").exists());
    assert!(!store.delete_session("deleted").await.unwrap());
    assert!(!store.delete_session("unknown").await.unwrap());
    assert_eq!(sessions(), ["kept", "kept"]);

    let next = Files::new(
        fixture.db.clone(),
        fixture.root.clone(),
        0,
        Arc::new(Notify::new()),
    );
    next.start();
    let kept = next
        .put(
            "kept".into(),
            "paste.txt".into(),
            b"kept".to_vec(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    for _ in 0..500 {
        if fixture.rows() == [format!("{}|-|1", kept.file_id)] {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(fixture.rows(), [format!("{}|-|1", kept.file_id)]);
    assert_eq!(fixture.entries(), [kept.file_id]);
    next.close().await;
    drop(store);
    fixture.close().await;
}

#[tokio::test]
async fn a_fork_persists_the_configuration_its_caller_read() {
    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("source").await;
    let read = store.session_config_text("source").await.unwrap().unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.language', 'ko') \
             WHERE session_id = 'source'",
            [],
        )
        .unwrap();
    store
        .fork_session("source", "fork", 0, &read)
        .await
        .unwrap();
    let stored: String = fixture
        .connection()
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id='fork'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, read);
    assert!(!stored.contains("\"language\""));

    drop(store);
    fixture.close().await;
}

#[tokio::test]
async fn a_fork_owns_output_registered_before_the_file_exists() {
    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("running-source").await;
    let log = fixture.home.join("command-output/running-source/exec.log");
    fixture
        .files
        .register("running-source".into(), log.clone())
        .await
        .unwrap();
    assert!(!log.exists());

    let config = store
        .session_config_text("running-source")
        .await
        .unwrap()
        .unwrap();
    store
        .fork_session("running-source", "running-fork", 0, &config)
        .await
        .unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, b"output").unwrap();

    assert!(store.delete_session("running-source").await.unwrap());
    assert_eq!(std::fs::read(&log).unwrap(), b"output");
    let owned: i64 = fixture
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM session_output_owners WHERE session_id='running-fork'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owned, 1, "the fork owns the file the command created");

    drop(store);
    fixture.close().await;
}

#[tokio::test]
async fn a_fork_waits_for_a_delete_that_removed_output() {
    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("paused-source").await;
    let log = fixture.home.join("command-output/paused-source/exec.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, b"output").unwrap();
    fixture
        .files
        .register("paused-source".into(), log.clone())
        .await
        .unwrap();

    let (reached, release) = pause_after_output_removal("paused-source");
    let deleting = {
        let store = store.clone();
        tokio::spawn(async move { store.delete_session("paused-source").await })
    };
    let _reached = reached.acquire().await.unwrap();
    let config = store
        .session_config_text("paused-source")
        .await
        .unwrap()
        .unwrap();
    let forking = {
        let store = store.clone();
        tokio::spawn(async move {
            store
                .fork_session("paused-source", "paused-fork", 0, &config)
                .await
        })
    };
    release.add_permits(1);
    assert!(deleting.await.unwrap().unwrap());
    assert!(forking.await.unwrap().is_err(), "the source is gone");
    let copied: i64 = fixture
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM session_output_owners WHERE session_id='paused-fork'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(copied, 0, "the fork owns no removed output");
    assert!(!log.exists());

    drop(store);
    fixture.close().await;
}

#[test]
fn a_windows_style_directory_pattern_matches_a_nested_row() {
    let pattern = like_prefix(Path::new(r"C:\data\command-output\S"), '\\');
    assert_eq!(pattern, r"C:\\data\\command-output\\S\\%");
    let connection = Connection::open_in_memory().unwrap();
    let matched: bool = connection
        .query_row(
            "SELECT ?1 LIKE ?2 ESCAPE '\\'",
            rusqlite::params![r"C:\data\command-output\S\exec.log", pattern],
            |row| row.get(0),
        )
        .unwrap();
    assert!(matched);
}

#[tokio::test]
async fn concurrent_deletes_remove_a_shared_output_directory() {
    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("source").await;
    let log = fixture.home.join("command-output/source/exec.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, b"output").unwrap();
    fixture
        .files
        .register("source".into(), log.clone())
        .await
        .unwrap();
    let config = store.session_config_text("source").await.unwrap().unwrap();
    store
        .fork_session("source", "fork", 0, &config)
        .await
        .unwrap();

    let (source, fork) = tokio::join!(store.delete_session("source"), store.delete_session("fork"));
    assert!(source.unwrap());
    assert!(fork.unwrap());
    assert!(
        !log.exists(),
        "the last owner's delete removes the directory"
    );
    let remaining: i64 = fixture
        .connection()
        .query_row("SELECT COUNT(*) FROM session_output_owners", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);

    drop(store);
    fixture.close().await;
}

#[tokio::test]
async fn a_delete_removes_shell_output_of_its_last_owner() {
    let fixture = Fixture::new().await;
    let platform = testing::platform_with(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "DELETE_FLOW",
            reason: "Deleting output runs no command".into(),
        })
        .unwrap()
        .with_home(fixture.home.clone()),
    );
    fixture
        .root
        .provide_as::<HostPlatform>(Arc::new(platform))
        .unwrap();
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("source").await;
    let log = fixture.home.join(".dim/exec/source/main/exec-1.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, b"output").unwrap();
    fixture
        .files
        .register("source".into(), log.clone())
        .await
        .unwrap();
    let config = store.session_config_text("source").await.unwrap().unwrap();
    store
        .fork_session("source", "fork", 0, &config)
        .await
        .unwrap();

    assert!(store.delete_session("source").await.unwrap());
    assert!(log.exists());
    assert!(store.delete_session("fork").await.unwrap());
    assert!(!log.exists());

    drop(store);
    fixture.close().await;
}

#[tokio::test]
async fn a_delete_removes_the_sessions_grants() {
    use dim_agent_types::grant::{GrantKind, GrantMode};

    let fixture = Fixture::new().await;
    let store = SessionStore::new(fixture.db.clone(), fixture.root.clone(), 0);
    fixture.session("deleted").await;
    store
        .add_grant(
            "deleted",
            PathBuf::from("/work/notes.md"),
            GrantKind::File,
            GrantMode::Write,
        )
        .await
        .unwrap();
    store
        .add_grant(
            "deleted",
            PathBuf::from("/work/notes"),
            GrantKind::Dir,
            GrantMode::Write,
        )
        .await
        .unwrap();
    assert_eq!(store.grants("deleted").await.unwrap().len(), 2);
    assert!(store.delete_session("deleted").await.unwrap());
    assert!(store.grants("deleted").await.unwrap().is_empty());
    drop(store);
    fixture.close().await;
}

async fn stored_size(files: &Files, session: &str, file_id: &str) -> Result<u64, SessionFileError> {
    files
        .size(session.into(), file_id.into(), CancellationToken::new())
        .await
}

#[tokio::test]
async fn a_lost_session_file_is_reported_missing_with_its_directory_present_or_gone() {
    let fixture = Fixture::new().await;
    fixture.session("owner").await;
    let stored = fixture
        .put("owner", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        stored_size(&fixture.files, "owner", &stored.file_id)
            .await
            .unwrap(),
        6
    );
    std::fs::remove_file(&stored.path).unwrap();
    assert_eq!(
        stored_size(&fixture.files, "owner", &stored.file_id)
            .await
            .unwrap_err()
            .code,
        SessionFileErrorCode::Missing
    );
    std::fs::remove_dir_all(stored.path.parent().unwrap()).unwrap();
    assert_eq!(
        stored_size(&fixture.files, "owner", &stored.file_id)
            .await
            .unwrap_err()
            .code,
        SessionFileErrorCode::Missing
    );
    fixture.close().await;
}

#[tokio::test]
async fn an_unowned_file_stays_not_found_and_a_non_file_entry_stays_a_storage_error() {
    let fixture = Fixture::new().await;
    fixture.session("owner").await;
    let stored = fixture
        .put("owner", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        stored_size(&fixture.files, "other", &stored.file_id)
            .await
            .unwrap_err()
            .code,
        SessionFileErrorCode::NotFound
    );
    std::fs::remove_file(&stored.path).unwrap();
    std::fs::create_dir(&stored.path).unwrap();
    assert_eq!(
        stored_size(&fixture.files, "owner", &stored.file_id)
            .await
            .unwrap_err()
            .code,
        SessionFileErrorCode::Storage
    );
    fixture.close().await;
}

struct MemoryRemoteBlobStore {
    objects: Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
    delete_attempts: Mutex<Vec<String>>,
    fail_delete_after: Mutex<Option<usize>>,
}

impl MemoryRemoteBlobStore {
    fn new() -> Self {
        Self {
            objects: Mutex::new(std::collections::BTreeMap::new()),
            delete_attempts: Mutex::new(Vec::new()),
            fail_delete_after: Mutex::new(None),
        }
    }
}

#[async_trait::async_trait]
impl BlobStore for MemoryRemoteBlobStore {
    fn kind(&self) -> BlobKind {
        BlobKind::Remote
    }

    async fn put(
        &self,
        key: &str,
        source: BlobPutSource,
        _cancel: &CancellationToken,
    ) -> std::result::Result<u64, BlobError> {
        let bytes = match source {
            BlobPutSource::Bytes(bytes) => bytes,
            BlobPutSource::File { path, .. } => {
                std::fs::read(path).map_err(|e| BlobError::Storage(e.to_string()))?
            }
        };
        let len = bytes.len() as u64;
        self.objects.lock().unwrap().insert(key.to_owned(), bytes);
        Ok(len)
    }

    async fn head(
        &self,
        key: &str,
        _cancel: &CancellationToken,
    ) -> std::result::Result<crate::storage::blob::BlobMeta, BlobError> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .map(|bytes| crate::storage::blob::BlobMeta {
                size: bytes.len() as u64,
            })
            .ok_or_else(|| BlobError::Missing(key.to_owned()))
    }

    async fn get_stream(
        &self,
        key: &str,
        _cancel: &CancellationToken,
    ) -> std::result::Result<crate::storage::blob::BlobStream, BlobError> {
        let bytes = self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| BlobError::Missing(key.to_owned()))?;
        let size = bytes.len() as u64;
        Ok(crate::storage::blob::BlobStream {
            size,
            stream: Box::pin(futures_util::stream::iter([Ok(bytes::Bytes::from(bytes))])),
        })
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: Option<u64>,
        _cancel: &CancellationToken,
    ) -> std::result::Result<crate::storage::blob::BlobRange, BlobError> {
        let bytes = self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| BlobError::Missing(key.to_owned()))?;
        let total_bytes = bytes.len() as u64;
        let start = (offset as usize).min(bytes.len());
        let end = match length {
            Some(len) => start.saturating_add(len as usize).min(bytes.len()),
            None => bytes.len(),
        };
        Ok(crate::storage::blob::BlobRange {
            bytes: bytes[start..end].to_vec(),
            total_bytes,
        })
    }

    async fn delete(
        &self,
        key: &str,
        _cancel: &CancellationToken,
    ) -> std::result::Result<(), BlobError> {
        let attempt = {
            let mut attempts = self.delete_attempts.lock().unwrap();
            attempts.push(key.to_owned());
            attempts.len()
        };
        if self
            .fail_delete_after
            .lock()
            .unwrap()
            .is_some_and(|limit| attempt > limit)
        {
            return Err(BlobError::Unavailable("simulated delete timeout".into()));
        }
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }

    async fn list(
        &self,
        prefix: &str,
        _cursor: Option<&str>,
        _cancel: &CancellationToken,
    ) -> std::result::Result<crate::storage::blob::BlobListPage, BlobError> {
        let keys = self
            .objects
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        Ok(crate::storage::blob::BlobListPage {
            keys,
            next_cursor: None,
        })
    }

    async fn delete_prefix(
        &self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> std::result::Result<(), BlobError> {
        let keys: Vec<String> = self
            .objects
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        for key in keys {
            self.delete(&key, cancel).await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn failed_delete_keeps_output_blobs_and_partial_post_delete_sweeps() {
    let fixture = Fixture::new().await;
    let blob = Arc::new(MemoryRemoteBlobStore::new());
    let store =
        SessionStore::with_blob_store(fixture.db.clone(), blob.clone(), fixture.root.clone(), 0);
    fixture.session("victim").await;
    fixture.session("retained").await;

    let spill_1 = fixture.home.join("spill-1.log");
    let spill_2 = fixture.home.join("spill-2.log");
    let retained_spill = fixture.home.join("retained.log");
    std::fs::write(&spill_1, b"first spill payload").unwrap();
    std::fs::write(&spill_2, b"second spill payload").unwrap();
    std::fs::write(&retained_spill, b"retained payload").unwrap();

    let files = Files::with_blob_store(
        fixture.db.clone(),
        blob.clone(),
        fixture.root.clone(),
        0,
        Arc::new(Notify::new()),
    );
    let ref_1 = files
        .store_output(
            "victim".into(),
            "task-1.log".into(),
            spill_1,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    let ref_2 = files
        .store_output(
            "victim".into(),
            "task-2.log".into(),
            spill_2,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    let ref_retained = files
        .store_output(
            "retained".into(),
            "keep.log".into(),
            retained_spill,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();

    STOP_AFTER_OUTPUT.lock().unwrap().push("victim".into());
    assert!(store.delete_session("victim").await.is_err());
    assert!(
        blob.delete_attempts.lock().unwrap().is_empty(),
        "no blob delete may occur before metadata deletion commits"
    );
    assert_eq!(
        files
            .read_output_range(
                "victim".into(),
                ref_1.clone(),
                0,
                64,
                CancellationToken::new()
            )
            .await
            .unwrap()
            .bytes,
        b"first spill payload"
    );
    assert_eq!(
        files
            .read_output_range(
                "victim".into(),
                ref_2.clone(),
                0,
                64,
                CancellationToken::new()
            )
            .await
            .unwrap()
            .bytes,
        b"second spill payload"
    );

    *blob.fail_delete_after.lock().unwrap() = Some(1);
    assert!(store.delete_session("victim").await.unwrap());
    assert_eq!(blob.delete_attempts.lock().unwrap().len(), 2);
    assert_eq!(blob.objects.lock().unwrap().len(), 2);
    assert_eq!(
        files
            .read_output_range(
                "retained".into(),
                ref_retained.clone(),
                0,
                64,
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .bytes,
        b"retained payload"
    );

    *blob.fail_delete_after.lock().unwrap() = None;
    assert!(files.sweep().await);
    let remaining: Vec<String> = blob.objects.lock().unwrap().keys().cloned().collect();
    assert_eq!(remaining, vec!["exec-output/retained/keep.log"]);

    files.close().await;
    drop(store);
    fixture.close().await;
}
