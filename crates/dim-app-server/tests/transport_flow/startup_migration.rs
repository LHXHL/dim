use super::launch_server::{socket_dir_in, try_launch_server_with};
use super::*;
use dim_agent_runtime::{ExternalProgress, SessionConfig, StoredEvent, TimelineKey, TimelineStore};
use dim_app_server::storage::{SqliteStorage, SqliteTimelineStore};
use rusqlite::{Connection, OptionalExtension, params};

async fn try_launch_server(
    socket_dir: std::path::PathBuf,
    config: ServerConfig,
) -> dim_app_server::Result<RunningServer> {
    try_launch_server_with(socket_dir, config, |_| {}).await
}

async fn append(
    store: &SqliteTimelineStore,
    key: TimelineKey,
    records: Vec<StoredEvent>,
) -> dim_agent_runtime::Result<()> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    store.append(
        key,
        records,
        Box::new(move |result| {
            let _ = sender.send(result);
        }),
    )?;
    tokio::time::timeout(Duration::from_secs(180), receiver)
        .await
        .expect("the writer did not publish the write")
        .unwrap()
}

fn text(sequence: u64, delta: &str) -> StoredEvent {
    StoredEvent {
        event: Arc::new(dim_agent_types::AgentEvent {
            id: format!("event-{sequence}"),
            sequence,
            create_at: 1000 + sequence,
            tags: Some(vec!["stored".into()]),
            parent_call_id: None,
            kind: dim_agent_types::EventKind::Text(dim_agent_types::DeltaData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                delta: delta.into(),
            }),
        }),
        trace: None,
        batch_end: sequence,
    }
}

fn decode_compact_id(uuid_id: i64, bytes: &[u8]) -> String {
    if uuid_id == 1 {
        uuid::Uuid::from_bytes(bytes.try_into().unwrap())
            .as_hyphenated()
            .to_string()
    } else {
        String::from_utf8(bytes.to_vec()).unwrap()
    }
}

async fn make_v61_store(path: &std::path::Path, events: u64) {
    make_v61_store_with_delta(path, events, |sequence| format!("delta {sequence}")).await
}

async fn make_v61_store_with_delta(
    path: &std::path::Path,
    events: u64,
    delta: impl Fn(u64) -> String,
) {
    let db = SqliteStorage::open(path.to_path_buf()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("migrate", &SessionConfig::default())
        .await
        .unwrap();
    let batch: Vec<_> = (1..=events)
        .map(|sequence| text(sequence, &delta(sequence)))
        .collect();
    append(
        &store,
        TimelineKey {
            session_id: "migrate".into(),
            branch_id: "main".into(),
        },
        batch,
    )
    .await
    .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(path).unwrap();
    downgrade_v62_to_v61(&connection);
    drop(connection);
}

fn downgrade_v62_to_v61(connection: &Connection) {
    type EventRow = (
        String,
        String,
        i64,
        i64,
        String,
        String,
        i64,
        Option<Vec<u8>>,
        i64,
        i64,
    );
    type SnapshotRow = (String, String, i64, String, i64, Vec<u8>, String);
    let events: Vec<EventRow> = connection
        .prepare(
            "SELECT session_id, branch_id, sequence, last_sequence, kind, body, uuid_id, event_id, context_render, context_state \
             FROM timeline_events",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let snapshots: Vec<SnapshotRow> = connection
        .prepare(
            "SELECT session_id, branch_id, sequence, interpreter, uuid_id, event_id, state \
             FROM timeline_snapshots",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let output_ids: Vec<(String, i64, Vec<u8>, String, i64, i64)> = connection
        .prepare(
            "SELECT session_id, uuid_id, event_id, branch_id, physical_sequence, logical_sequence \
             FROM timeline_output_ids",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let has_encoding = connection
        .query_row(
            "SELECT 1 FROM pragma_table_info('timeline_content') WHERE name='encoding'",
            [],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some();
    let content: Vec<(String, String, String, rusqlite::types::Value, i64)> =
        if has_encoding {
            connection
            .prepare(
                "SELECT session_id, lower(hex(hash)), kind, body, encoding FROM timeline_content",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        } else {
            connection
                .prepare("SELECT session_id, lower(hex(hash)), kind, body FROM timeline_content")
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, 0))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
    let array_elements: Vec<(String, String, i64, String, Option<i64>)> = connection
        .prepare(
            "SELECT session_id, lower(hex(array_id)), element_index, lower(hex(content_ref)), array_length \
             FROM timeline_array_elements",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();

    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP INDEX IF EXISTS timeline_history_anchors;
             DROP INDEX IF EXISTS timeline_events_by_kind;
             DROP INDEX IF EXISTS timeline_policy_turns;
             DROP TRIGGER IF EXISTS timeline_text_delete;
             DROP TABLE IF EXISTS timeline_text;
             DROP TABLE IF EXISTS timeline_text_fts;
             DROP TABLE IF EXISTS timeline_text_watermarks;
             DROP TABLE IF EXISTS timeline_output_ids;
             DROP TABLE IF EXISTS timeline_array_elements;
             DROP TABLE IF EXISTS timeline_content;
             DROP TABLE IF EXISTS timeline_snapshots;
             DROP TABLE IF EXISTS timeline_events;",
        )
        .unwrap();

    let v61_stmts = [
        "CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id))",
        "CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id))",
        "CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, event_id TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence))",
        "CREATE INDEX timeline_events_by_id ON timeline_events(session_id, event_id) WHERE event_id IS NOT NULL",
        "CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE kind = 'stop/interrupt' AND json_extract(body, '$.record.event.data.scope') = 'branch'",
        "CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence) WHERE coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')) IS NOT NULL",
        "CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence) WHERE json_extract(body,'$.record.event.data.input_id') IS NOT NULL",
        "CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence) WHERE json_type(body,'$.record.event.data.user') IS NOT NULL",
        "CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, json_extract(body, '$.record.event.data.submission_id'), sequence) WHERE kind = 'input/message'",
        "CREATE INDEX timeline_events_turns ON timeline_events(session_id,branch_id,kind,coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')),sequence) WHERE coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')) IS NOT NULL",
        "CREATE INDEX timeline_events_scopes ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.scope.kind'),json_extract(body,'$.record.event.data.scope.timeline'),json_extract(body,'$.record.event.data.scope.id'),json_extract(body,'$.record.event.data.status'),sequence) WHERE kind='context/scope'",
        "CREATE INDEX timeline_events_source_positions ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.epoch'),json_extract(body,'$.record.event.data.current.at.branch'),json_extract(body,'$.record.event.data.current.at.sequence'),sequence) WHERE kind='context-usage/recovered'",
        "CREATE INDEX timeline_events_context ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1 OR context_state = 1",
        "CREATE TABLE timeline_array_elements (session_id TEXT NOT NULL, array_id TEXT NOT NULL, element_index INTEGER NOT NULL CHECK(element_index >= 0), content_ref TEXT NOT NULL, array_length INTEGER, PRIMARY KEY(session_id, array_id, element_index), CHECK((element_index = 0 AND array_length IS NOT NULL AND array_length > 0) OR (element_index > 0 AND array_length IS NULL)))",
        "CREATE TABLE timeline_output_ids (session_id TEXT NOT NULL,event_id TEXT NOT NULL,branch_id TEXT NOT NULL,physical_sequence INTEGER NOT NULL CHECK(physical_sequence > 0),logical_sequence INTEGER NOT NULL CHECK(logical_sequence >= physical_sequence),PRIMARY KEY(session_id,event_id))",
        "CREATE INDEX timeline_output_ids_by_position ON timeline_output_ids(session_id,branch_id,physical_sequence,logical_sequence,event_id)",
        "CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL, physical_sequence INTEGER NOT NULL, property TEXT NOT NULL, partition_key TEXT NOT NULL, UNIQUE(session_id, branch_id, sequence, property))",
        "CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, sequence)",
        "CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1')",
        "CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END",
        "CREATE TABLE timeline_text_tails (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, request_id TEXT NOT NULL, tail TEXT NOT NULL, PRIMARY KEY(session_id, branch_id, request_id))",
    ];
    for sql in v61_stmts {
        connection.execute_batch(sql).unwrap();
    }
    for (session, hash, kind, body, encoding) in content {
        let body = crate::content_encoding::stored_content_text(body, encoding);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id, hash, kind, body) VALUES (?1, ?2, ?3, ?4)",
                params![session, hash, kind, body],
            )
            .unwrap();
    }
    for (session, branch, seq, last, kind, body, uuid_id, event_id, render, state) in events {
        let id = event_id.map(|bytes| decode_compact_id(uuid_id, &bytes));
        connection
            .execute(
                "INSERT INTO timeline_events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![session, branch, seq, last, kind, body, id, render, state],
            )
            .unwrap();
    }
    for (session, branch, seq, interpreter, uuid_id, event_id, state) in snapshots {
        let id = decode_compact_id(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_snapshots VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![session, branch, seq, interpreter, id, state],
            )
            .unwrap();
    }
    for (session, uuid_id, event_id, branch, physical, logical) in output_ids {
        let id = decode_compact_id(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_output_ids VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session, id, branch, physical, logical],
            )
            .unwrap();
    }
    for (session, array_id, element_index, content_ref, array_length) in array_elements {
        connection
            .execute(
                "INSERT INTO timeline_array_elements VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session, array_id, element_index, content_ref, array_length],
            )
            .unwrap();
    }
    connection
        .execute_batch(
            "DROP INDEX IF EXISTS timeline_member_nodes_by_session;
             DROP TABLE IF EXISTS workspace_grants;
             PRAGMA legacy_alter_table=ON;
             ALTER TABLE session_grants RENAME TO session_grants_v66;
             CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path));
             INSERT INTO session_grants SELECT session_id, path, kind, mode FROM session_grants_v66;
             DROP TABLE session_grants_v66;
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 61));
             INSERT INTO agent_store_format VALUES (61);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_migrating_store_with_progress_outlives_a_small_startup_timeout() {
    let socket_dir = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 16_000).await;

    let config = ServerConfig {
        database_path: Some(database),
        startup_timeout: Duration::from_millis(600),
        ..ServerConfig::default()
    };
    let server = tokio::time::timeout(
        Duration::from_secs(120),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("the daemon did not finish starting in time")
    .unwrap();
    assert!(
        server.unix_path.as_ref().is_some_and(|path| path.exists()),
        "the daemon must bind its socket after the migration"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_that_needs_no_migration_starts_within_the_same_budget() {
    let socket_dir = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    let existing = SqliteStorage::open(database.clone()).unwrap();
    existing.close().await.unwrap();
    assert_eq!(
        stored_format(&database),
        Some(i64::from(dim_app_server::storage::STORE_FORMAT))
    );

    let config = ServerConfig {
        database_path: Some(database.clone()),
        startup_timeout: Duration::from_secs(5),
        ..ServerConfig::default()
    };
    let started = std::time::Instant::now();
    let server = tokio::time::timeout(
        Duration::from_secs(30),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("the daemon did not finish starting in time")
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "opening an existing v64 store must stay well inside the startup timeout: {:?}",
        started.elapsed()
    );
    assert!(
        server.unix_path.as_ref().is_some_and(|path| path.exists()),
        "the daemon must bind its socket"
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        stored_format(&database),
        Some(i64::from(dim_app_server::storage::STORE_FORMAT))
    );
}

struct StallGate {
    entered: std::sync::Mutex<bool>,
    release: std::sync::Condvar,
}

impl StallGate {
    fn new() -> Self {
        Self {
            entered: std::sync::Mutex::new(false),
            release: std::sync::Condvar::new(),
        }
    }

    fn reset(&self) {
        *self.entered.lock().unwrap() = false;
    }

    fn entered(&self) -> bool {
        *self.entered.lock().unwrap()
    }

    fn block(&self, hold: Duration) {
        let deadline = std::time::Instant::now() + hold;
        let mut entered = self.entered.lock().unwrap();
        *entered = true;
        self.release.notify_all();
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = self.release.wait_timeout(entered, remaining).unwrap();
            entered = next;
        }
    }
}

fn after_copy_gate() -> &'static StallGate {
    static GATE: std::sync::OnceLock<StallGate> = std::sync::OnceLock::new();
    GATE.get_or_init(StallGate::new)
}

fn stalls_after_copy(stage: &str) -> dim_agent_runtime::Result<()> {
    if stage == "after_copy" {
        after_copy_gate().block(Duration::from_millis(1500));
    }
    Ok(())
}

fn stalls_before_quick_check(stage: &str) -> dim_agent_runtime::Result<()> {
    if stage == "before_quick_check" {
        quick_check_gate().block(Duration::from_millis(2500));
    }
    Ok(())
}

fn quick_check_gate() -> &'static StallGate {
    static GATE: std::sync::OnceLock<StallGate> = std::sync::OnceLock::new();
    GATE.get_or_init(StallGate::new)
}

struct KillOnDrop(std::process::Child);

impl KillOnDrop {
    fn spawn(mut command: std::process::Command) -> (Self, std::process::ChildStderr) {
        let mut child = command.spawn().expect("the daemon binary must spawn");
        let stderr = child.stderr.take().expect("stderr must be piped");
        (Self(child), stderr)
    }
}

impl std::ops::Deref for KillOnDrop {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_startup_migration_times_out_and_recovers() {
    let socket_dir = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    after_copy_gate().reset();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 64).await;
    assert_eq!(stored_format(&database), Some(61));
    let baseline_events: i64 =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT count(*) FROM timeline_events", [], |row| row.get(0))
            .unwrap();

    let config = ServerConfig {
        database_path: Some(database.clone()),
        output_root: Some(directory.path().join("output")),
        startup_timeout: Duration::from_millis(500),
        testing_migration_fault: Some(stalls_after_copy),
        ..ServerConfig::default()
    };
    let started = std::time::Instant::now();
    let failure = match tokio::time::timeout(
        Duration::from_secs(15),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("a stalled startup migration must fail within the outer timeout")
    {
        Ok(server) => {
            server.shutdown();
            server.join().await.unwrap();
            panic!("a startup migration that stops making progress must time out");
        }
        Err(failure) => failure,
    };
    assert!(
        failure.to_string().contains("timed out"),
        "the watchdog must cancel the stalled migration: {failure}"
    );
    assert!(
        after_copy_gate().entered(),
        "the migration must reach the after_copy fault point before the watchdog fires"
    );
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the cooperative cancellation must unwind before the 10s cancellation join budget: {:?}",
        started.elapsed()
    );
    assert_eq!(
        stored_format(&database),
        Some(61),
        "the cancelled migration must not have cut over to v64"
    );
    let staging = std::path::PathBuf::from(format!("{}.migrate-staging", database.display()));
    assert!(
        !staging.exists(),
        "the cancelled migration must clean its staging database before releasing the lease"
    );

    let restart = ServerConfig {
        database_path: Some(database.clone()),
        output_root: Some(directory.path().join("output")),
        ..ServerConfig::default()
    };
    let server = tokio::time::timeout(
        Duration::from_secs(30),
        try_launch_server(socket_dir_in(socket_dir.path()), restart),
    )
    .await
    .expect("the recovered daemon did not start in time")
    .expect("the store must reopen immediately once the cancelled migration has unwound");
    assert!(
        server.unix_path.as_ref().is_some_and(|path| path.exists()),
        "the recovered daemon must bind its socket"
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        stored_format(&database),
        Some(i64::from(dim_app_server::storage::STORE_FORMAT)),
        "the restarted migration must finish upgrading the store"
    );
    let events: i64 =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT count(*) FROM timeline_events", [], |row| row.get(0))
            .unwrap();
    assert_eq!(
        events, baseline_events,
        "the recovered store must preserve every event after cooperative cancellation"
    );
}

fn stored_format(database: &std::path::Path) -> Option<i64> {
    Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .and_then(|connection| {
            connection
                .query_row("SELECT version FROM agent_store_format", [], |row| {
                    row.get(0)
                })
                .ok()
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_progressing_migration_reports_until_it_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 6000).await;

    let external = ExternalProgress::testing();
    let probe = external.clone();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let sampler = std::thread::spawn(move || {
        let mut samples: Vec<Option<tokio::time::Instant>> = Vec::new();
        loop {
            samples.push(probe.last());
            match stop_rx.recv_timeout(Duration::from_millis(100)) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        samples
    });
    struct SamplerJoin(
        std::sync::mpsc::Sender<()>,
        Option<std::thread::JoinHandle<Vec<Option<tokio::time::Instant>>>>,
    );
    impl SamplerJoin {
        fn finish(mut self) -> Vec<Option<tokio::time::Instant>> {
            let _ = self.0.send(());
            self.1.take().unwrap().join().unwrap()
        }
    }
    impl Drop for SamplerJoin {
        fn drop(&mut self) {
            let _ = self.0.send(());
            if let Some(sampler) = self.1.take() {
                let _ = sampler.join();
            }
        }
    }
    let sampler = SamplerJoin(stop_tx, Some(sampler));

    dim_app_server::storage::migrate_store_prepare_with_fault(
        database.clone(),
        None,
        Some(external),
    )
    .unwrap();
    let finished = tokio::time::Instant::now();
    let samples = sampler.finish();

    let distinct: Vec<tokio::time::Instant> = samples
        .iter()
        .flatten()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(
        distinct.len() > 1,
        "a progressing migration must keep reporting new progress to the startup watchdog"
    );
    let mut worst_gap = Duration::ZERO;
    let mut last: Option<tokio::time::Instant> = None;
    for sample in &distinct {
        if let Some(before) = last {
            worst_gap = worst_gap.max(sample.duration_since(before));
        }
        last = Some(*sample);
    }
    assert!(
        worst_gap < Duration::from_millis(1500),
        "no migration phase may stay silent past the watchdog window; worst gap {worst_gap:?}"
    );
    let final_report = last.expect("the migration reported progress");
    assert!(
        finished.duration_since(final_report) < Duration::from_millis(1500),
        "the last migration phases must still renew the watchdog; finished {finished:?} last report {final_report:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_store_with_a_fast_row_copy_still_outlives_a_small_startup_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store_with_delta(&database, 30, |_| "x".repeat(4 * 1024 * 1024)).await;

    let socket_dir = tempfile::tempdir().unwrap();
    let clock = dim_agent_runtime::TestStartupClock::new();
    let config = ServerConfig {
        database_path: Some(database),
        startup_timeout: Duration::from_secs(1),
        testing_startup_clock: Some(clock.clone()),
        ..ServerConfig::default()
    };
    type CrossingProbe = Arc<std::sync::Mutex<Option<(bool, Duration, Option<Duration>)>>>;
    fn drive_virtual_time(
        clock: dim_agent_runtime::TestStartupClock,
        timeout: Duration,
        stop: Arc<std::sync::atomic::AtomicBool>,
        crossing: CrossingProbe,
    ) {
        let step = timeout / 20;
        let mut seen = 0u64;
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            if clock.waiting_elapsed().is_some() {
                return;
            }
            if !clock.wait_for_copy_progress(seen + 1, Duration::from_secs(30)) {
                return;
            }
            seen += 1;
            if seen == 25 {
                *crossing.lock().unwrap() =
                    Some((clock.is_leased(), clock.elapsed(), clock.waiting_elapsed()));
            }
            clock.advance(step);
        }
    }
    struct DriverGuard {
        stop: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for DriverGuard {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let crossing: CrossingProbe = Arc::new(std::sync::Mutex::new(None));
    clock.wait_for_copy_progress(0, Duration::ZERO);
    let driving_clock = clock.clone();
    let driving_stop = stop.clone();
    let driving_crossing = crossing.clone();
    let driver = std::thread::spawn(move || {
        drive_virtual_time(
            driving_clock,
            Duration::from_secs(1),
            driving_stop,
            driving_crossing,
        );
    });
    let _driver = DriverGuard {
        stop,
        thread: Some(driver),
    };
    let server = tokio::time::timeout(
        Duration::from_secs(120),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("the daemon did not finish starting in time")
    .unwrap();
    assert!(
        server.unix_path.as_ref().is_some_and(|path| path.exists()),
        "the daemon must bind its socket after a migration dominated by its verify and copy phases"
    );
    let (leased, elapsed_at_crossing, waiting_at_crossing) = crossing
        .lock()
        .unwrap()
        .expect("the driver must reach the twenty-fifth copy milestone before the wait ends");
    assert!(
        !leased,
        "the migration must still be copying outside any lease when virtual time crosses the startup budget"
    );
    assert!(
        elapsed_at_crossing > Duration::from_secs(1),
        "the copy must still be underway after virtual time crosses one startup timeout: {elapsed_at_crossing:?}"
    );
    assert_eq!(
        waiting_at_crossing, None,
        "the startup wait must still be active when the copy crosses the startup budget"
    );
    assert!(
        clock
            .waiting_elapsed()
            .is_some_and(|elapsed| { elapsed > Duration::from_secs(1) }),
        "the virtual clock must cross one startup timeout while the watchdog is still waiting: {:?}",
        clock.waiting_elapsed()
    );
    assert!(
        clock.count_copy_progress() >= 30,
        "copying 30 rows of 4 MiB must yield at least 30 incremental copy progress reports, got {}",
        clock.count_copy_progress()
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_covers_the_post_commit_verification_of_the_installed_store() {
    let socket_dir = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    quick_check_gate().reset();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 64).await;

    let config = ServerConfig {
        database_path: Some(database),
        output_root: Some(directory.path().join("output")),
        startup_timeout: Duration::from_millis(800),
        testing_migration_fault: Some(stalls_before_quick_check),
        ..ServerConfig::default()
    };
    let server = tokio::time::timeout(
        Duration::from_secs(60),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("the daemon did not finish starting in time")
    .unwrap();
    assert!(
        quick_check_gate().entered(),
        "the migration must reach the quick check on the installed database"
    );
    assert!(
        server.unix_path.as_ref().is_some_and(|path| path.exists()),
        "a stall inside the leased quick check must not trip the watchdog"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_exits_within_a_bounded_time_when_startup_times_out() {
    use std::io::Read;
    use std::process::Stdio;

    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let database = home.join("dimcode.sqlite");
    make_v61_store(&database, 2000).await;
    let baseline_events: i64 = Connection::open(&database)
        .unwrap()
        .query_row("SELECT count(*) FROM timeline_events", [], |row| row.get(0))
        .unwrap();
    let socket_dir = directory.path().join("socket");
    std::fs::create_dir(&socket_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let socket = socket_dir.join("daemon.sock");

    let spawn = |stall: bool| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"));
        command
            .arg("--mock-model")
            .arg("--home")
            .arg(&home)
            .arg("--unix")
            .arg(&socket)
            .arg("--no-ws")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "800")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if stall {
            command.env("DIM_TEST_MIGRATION_STALL_AT", "after_copy");
        }
        KillOnDrop::spawn(command)
    };

    let started = std::time::Instant::now();
    let (mut daemon, stderr) = spawn(true);
    let draining = std::thread::spawn(move || {
        let mut collected = String::new();
        let mut stderr = stderr;
        let _ = stderr.read_to_string(&mut collected);
        collected
    });
    let (status, daemon) = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        loop {
            if let Some(status) = daemon.try_wait().unwrap() {
                return (Some(status), daemon);
            }
            if std::time::Instant::now() >= deadline {
                return (None, daemon);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })
    .await
    .unwrap();
    drop(daemon);
    let stderr = draining.join().expect("the stderr drain thread panicked");
    let elapsed = started.elapsed();
    let status = status.unwrap_or_else(|| {
        panic!("the daemon never exited after its startup timed out; stderr:\n{stderr}");
    });
    assert!(
        elapsed < Duration::from_secs(25),
        "the daemon must exit in bounded time once startup fails: {elapsed:?}"
    );
    assert!(
        !status.success(),
        "a startup that timed out must exit with a failure: {status}"
    );
    assert!(
        stderr.contains("dim-test-migration-stall: reached after_copy"),
        "the stalled daemon must reach the after_copy migration fault point: {stderr}"
    );
    assert!(
        stderr.contains("timed out"),
        "the daemon must report the startup watchdog firing: {stderr}"
    );
    assert!(
        stderr.contains("cancellation budget"),
        "a parked migration thread must trigger the bounded cancellation join error: {stderr}"
    );
    assert!(
        !stderr.contains("the next startup recovers through the cutover journal"),
        "a migration timed out before cutover must not claim cutover journal recovery: {stderr}"
    );
    assert_eq!(
        stored_format(&database),
        Some(61),
        "the timed-out daemon must not have upgraded the store before exiting"
    );

    let (mut daemon, mut stderr_pipe) = spawn(false);
    let recovered = std::time::Instant::now();
    while !socket.exists() {
        if let Some(status) = daemon.try_wait().unwrap() {
            let mut output = String::new();
            stderr_pipe.read_to_string(&mut output).unwrap();
            panic!("the recovering daemon exited before binding its socket ({status}): {output}");
        }
        assert!(
            recovered.elapsed() < Duration::from_secs(25),
            "the daemon never recovered the store the timed-out startup abandoned"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(daemon);
    let events: i64 =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT count(*) FROM timeline_events", [], |row| row.get(0))
            .unwrap();
    assert_eq!(
        events, baseline_events,
        "the recovered store keeps the migrated rows"
    );
    assert_eq!(
        stored_format(&database),
        Some(i64::from(dim_app_server::storage::STORE_FORMAT)),
        "the recovered store must finish the upgrade"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_v64_store_does_not_receive_a_migration_lease() {
    let socket_dir = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    let existing = SqliteStorage::open(database.clone()).unwrap();
    existing.close().await.unwrap();
    {
        let connection = Connection::open(&database).unwrap();
        connection
            .pragma_update(None, "journal_mode", "DELETE")
            .unwrap();
    }
    assert_eq!(
        stored_format(&database),
        Some(i64::from(dim_app_server::storage::STORE_FORMAT))
    );

    let reader =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    reader
        .execute_batch("BEGIN; SELECT version FROM agent_store_format;")
        .unwrap();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let holder = tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_millis(1500), release_rx).await;
        drop(reader);
    });

    let config = ServerConfig {
        database_path: Some(database.clone()),
        output_root: Some(directory.path().join("output")),
        startup_timeout: Duration::from_millis(500),
        ..ServerConfig::default()
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        try_launch_server(socket_dir_in(socket_dir.path()), config),
    )
    .await
    .expect("an ordinary v64 startup stall must settle within the outer timeout");
    let _ = release_tx.send(());
    holder.await.unwrap();

    let failure = match outcome {
        Ok(server) => {
            server.shutdown();
            server.join().await.unwrap();
            panic!(
                "an ordinary v64 store stalled while switching to WAL must time out instead of receiving a migration lease"
            );
        }
        Err(failure) => failure,
    };
    assert!(
        failure.to_string().contains("timed out"),
        "an ordinary v64 store must fail with the startup timeout: {failure}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cutover_failure_reports_the_actual_backup_path_from_the_journal() {
    fn fail_after_rename_first(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "after_rename" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected after_rename first".into(),
            ));
        }
        Ok(())
    }

    fn fail_after_rename_retry(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "after_rename" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected after_rename retry".into(),
            ));
        }
        Ok(())
    }

    fn fail_before_swap(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "before_swap" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected before_swap".into(),
            ));
        }
        Ok(())
    }

    let read_journal_backup = |database: &std::path::Path| -> std::path::PathBuf {
        let journal_path =
            std::path::PathBuf::from(format!("{}.migrate-commit", database.display()));
        let journal: Value = serde_json::from_slice(
            &std::fs::read(&journal_path)
                .expect("cutover failure must leave the cutover journal on disk"),
        )
        .expect("cutover journal must be valid json");
        std::path::PathBuf::from(
            journal
                .get("backup")
                .and_then(Value::as_str)
                .expect("cutover journal must record the backup path"),
        )
    };

    for occupy_with_dir in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("dimcode.sqlite");
        make_v61_store(&database, 32).await;
        let canonical = database.canonicalize().unwrap();
        let default_backup = std::path::PathBuf::from(format!("{}.v61.bak", canonical.display()));
        if occupy_with_dir {
            std::fs::create_dir(&default_backup).unwrap();
        } else {
            std::fs::write(&default_backup, b"older-backup").unwrap();
        }

        if !occupy_with_dir {
            let pre_swap_error = dim_app_server::storage::migrate_store_prepare_with_fault(
                database.clone(),
                Some(fail_before_swap),
                None,
            )
            .expect_err("before_swap fault must fail before creating a cutover journal");
            let pre_swap_detail = pre_swap_error.to_string();
            assert!(
                pre_swap_detail.contains("injected before_swap"),
                "before_swap failure must report the injected fault: {pre_swap_detail}"
            );
            let pre_swap_note = read_own_startup_failure_note(&canonical);
            assert!(
                pre_swap_note.contains(&format!("Migration error: {pre_swap_detail}")),
                "before_swap note must record the exact migration error detail: {pre_swap_note}"
            );
            assert!(
                pre_swap_note.contains(&format!(
                    "The store at {} was left exactly as it was.",
                    canonical.display()
                )),
                "failure before cutover must report the store untouched even when an older .bak exists: {pre_swap_note}"
            );
            assert!(
                !pre_swap_note.contains("The pre-migration copy is kept at"),
                "failure before cutover must not claim an older backup as this run's copy: {pre_swap_note}"
            );
            assert!(
                !pre_swap_note.contains(&default_backup.display().to_string()),
                "failure before cutover must not name the unrelated default backup: {pre_swap_note}"
            );
        }

        let first_error = dim_app_server::storage::migrate_store_prepare_with_fault(
            database.clone(),
            Some(fail_after_rename_first),
            None,
        )
        .expect_err("after_rename fault must fail after cutover journal creation");
        let first_detail = first_error.to_string();
        assert!(
            first_detail.contains("injected after_rename first"),
            "after_rename failure must report the first injected fault: {first_detail}"
        );
        let actual_backup = read_journal_backup(&canonical);
        assert_ne!(
            actual_backup, default_backup,
            "an occupied default backup slot must cause migration to pick a timestamped backup"
        );
        assert!(
            actual_backup.is_file(),
            "the actual backup recorded in PendingCutover must exist on disk"
        );

        let note = read_own_startup_failure_note(&canonical);
        assert!(
            note.contains(&format!("Migration error: {first_detail}")),
            "after_rename note must record the first injected fault detail: {note}"
        );
        assert!(
            note.contains(&format!(
                "The pre-migration copy is kept at {}.",
                actual_backup.display()
            )),
            "failure note must point to PendingCutover.backup ({}) instead of default slot: {note}",
            actual_backup.display()
        );
        assert!(
            !note.contains("was left exactly as it was"),
            "failure after rename must never claim the canonical store was left untouched: {note}"
        );

        let retry_error = dim_app_server::storage::migrate_store_prepare_with_fault(
            database.clone(),
            Some(fail_after_rename_retry),
            None,
        )
        .expect_err("retrying a pending cutover with after_rename fault must fail again");
        let retry_detail = retry_error.to_string();
        assert!(
            retry_detail.contains("injected after_rename retry"),
            "retried cutover failure must report the retry injected fault: {retry_detail}"
        );
        let retry_note = read_own_startup_failure_note(&canonical);
        assert!(
            retry_note.contains(&format!("Migration error: {retry_detail}")),
            "retry note must be freshly generated with the retry fault detail: {retry_note}"
        );
        assert!(
            !retry_note.contains("injected after_rename first"),
            "retry note must replace the prior attempt's note: {retry_note}"
        );
        assert!(
            retry_note.contains(&format!(
                "The pre-migration copy is kept at {}.",
                actual_backup.display()
            )),
            "retrying a pending cutover must still report PendingCutover.backup: {retry_note}"
        );
        assert!(
            !retry_note.contains("was left exactly as it was"),
            "retrying a pending cutover must never claim the canonical store was left untouched: {retry_note}"
        );

        let recovered = SqliteStorage::open(database.clone())
            .expect("subsequent startup must recover from the pending cutover journal");
        recovered.close().await.unwrap();
        assert_eq!(
            stored_format(&canonical),
            Some(i64::from(dim_app_server::storage::STORE_FORMAT))
        );
        assert!(
            actual_backup.is_file(),
            "recovery must preserve the timestamped backup"
        );
        if !occupy_with_dir {
            assert_eq!(
                std::fs::read(&default_backup).unwrap(),
                b"older-backup",
                "the pre-existing default backup file must remain untouched"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_final_dir_sync_failure_after_journal_removal_still_reports_the_actual_backup() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreDirMode(std::path::PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    struct QuickCheckDirLock {
        directory: std::path::PathBuf,
        journal: std::path::PathBuf,
        remove_backup_before_lock: bool,
        captured_backup: Option<std::path::PathBuf>,
    }

    static QUICK_CHECK_DIR_LOCK: std::sync::Mutex<Option<QuickCheckDirLock>> =
        std::sync::Mutex::new(None);

    struct ClearQuickCheckDirLock;
    impl Drop for ClearQuickCheckDirLock {
        fn drop(&mut self) {
            *QUICK_CHECK_DIR_LOCK.lock().unwrap() = None;
        }
    }

    fn lock_dir_before_quick_check(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "before_quick_check" {
            let mut slot = QUICK_CHECK_DIR_LOCK.lock().unwrap();
            let lock = slot
                .as_mut()
                .expect("before_quick_check hook must hold a test-owned directory");
            let journal: Value = serde_json::from_slice(
                &std::fs::read(&lock.journal)
                    .expect("cutover journal must still exist at before_quick_check"),
            )
            .expect("cutover journal must be valid json");
            let backup = std::path::PathBuf::from(
                journal
                    .get("backup")
                    .and_then(Value::as_str)
                    .expect("cutover journal must record the backup path"),
            );
            assert_eq!(
                backup.parent(),
                Some(lock.directory.as_path()),
                "recorded backup must live inside the test-owned directory"
            );
            if lock.remove_backup_before_lock {
                std::fs::remove_file(&backup)
                    .expect("removing the recorded backup inside the test directory must succeed");
            }
            lock.captured_backup = Some(backup);
            std::fs::set_permissions(&lock.directory, std::fs::Permissions::from_mode(0o300))
                .expect("setting the test-owned temp directory to 0o300 must succeed");
        }
        Ok(())
    }

    fn fail_after_rename_for_retry_setup(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "after_rename" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected after_rename before final sync retry".into(),
            ));
        }
        Ok(())
    }

    enum Case {
        FreshDefaultBackup,
        FreshTimestampedBackup,
        RetryPendingCutover,
        FreshMissingBackup,
    }

    for case in [
        Case::FreshDefaultBackup,
        Case::FreshTimestampedBackup,
        Case::RetryPendingCutover,
        Case::FreshMissingBackup,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let dir_path = directory.path().canonicalize().unwrap();
        let _restore = RestoreDirMode(dir_path.clone());
        let database = dir_path.join("dimcode.sqlite");
        make_v61_store(&database, 32).await;
        let default_backup = std::path::PathBuf::from(format!("{}.v61.bak", database.display()));
        let journal_path =
            std::path::PathBuf::from(format!("{}.migrate-commit", database.display()));

        if matches!(case, Case::FreshTimestampedBackup) {
            std::fs::write(&default_backup, b"older-backup").unwrap();
        }
        if matches!(case, Case::RetryPendingCutover) {
            let setup_error = dim_app_server::storage::migrate_store_prepare_with_fault(
                database.clone(),
                Some(fail_after_rename_for_retry_setup),
                None,
            )
            .expect_err("retry setup must fail after writing the cutover journal");
            assert!(
                setup_error
                    .to_string()
                    .contains("injected after_rename before final sync retry"),
                "retry setup must fail at the injected after_rename point: {setup_error}"
            );
            assert!(
                journal_path.is_file(),
                "retry setup must leave the cutover journal on disk"
            );
        }

        let _clear = ClearQuickCheckDirLock;
        *QUICK_CHECK_DIR_LOCK.lock().unwrap() = Some(QuickCheckDirLock {
            directory: dir_path.clone(),
            journal: journal_path.clone(),
            remove_backup_before_lock: matches!(case, Case::FreshMissingBackup),
            captured_backup: None,
        });

        let failure = dim_app_server::storage::migrate_store_prepare_with_fault(
            database.clone(),
            Some(lock_dir_before_quick_check),
            None,
        )
        .expect_err("final parent-dir sync on a 0o300 directory must fail");
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o700)).unwrap();

        let actual_backup = QUICK_CHECK_DIR_LOCK
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .captured_backup
            .expect("before_quick_check must have run and captured the backup path");

        assert!(
            !journal_path.exists(),
            "the cutover journal must already be removed before the final parent-dir sync fails"
        );
        assert_eq!(
            stored_format(&database),
            Some(i64::from(dim_app_server::storage::STORE_FORMAT)),
            "the migrated current-format store must already be installed at the canonical path"
        );

        let detail = failure.to_string();
        let note = read_own_startup_failure_note(&database);
        assert!(
            note.contains(&format!("Migration error: {detail}")),
            "startup failure note must record the exact final-sync error detail: {note}"
        );
        assert!(
            !note.contains("injected after_rename before final sync retry"),
            "startup failure note must be freshly rewritten for the final-sync failure: {note}"
        );
        assert!(
            !note.contains("was left exactly as it was"),
            "a post-cutover final sync failure must never claim the canonical store was left untouched: {note}"
        );

        if matches!(case, Case::FreshMissingBackup) {
            assert!(
                !actual_backup.exists(),
                "the missing-backup case must have deleted the recorded backup"
            );
            assert!(
                note.contains("Existing data is still beside the store."),
                "post-cutover failure without an existing backup must report the neutral fallback: {note}"
            );
            assert!(
                !note.contains("The pre-migration copy is kept at"),
                "post-cutover failure without an existing backup must not point to a deleted path: {note}"
            );
            assert!(
                !note.contains(&actual_backup.display().to_string()),
                "post-cutover failure without an existing backup must not name the deleted backup path: {note}"
            );
        } else {
            assert!(
                actual_backup.is_file(),
                "the recorded backup must exist on disk after final sync failure"
            );
            assert_eq!(
                stored_format(&actual_backup),
                Some(61),
                "the recorded backup must still hold the pre-migration v61 store"
            );
            if matches!(case, Case::FreshTimestampedBackup) {
                assert_ne!(
                    actual_backup, default_backup,
                    "an occupied default slot must record a timestamped backup"
                );
                assert_eq!(
                    std::fs::read(&default_backup).unwrap(),
                    b"older-backup",
                    "an unrelated default backup must remain untouched"
                );
            }
            assert!(
                note.contains(&format!(
                    "The pre-migration copy is kept at {}.",
                    actual_backup.display()
                )),
                "post-cutover final sync failure must still report the actual backup ({}) after journal removal: {note}",
                actual_backup.display()
            );
            assert!(
                !note.contains("Existing data is still beside the store."),
                "post-cutover final sync failure with an existing backup must name the backup instead of falling back: {note}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_corrupted_cutover_journal_reports_the_error_without_claiming_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 32).await;
    let canonical = database.canonicalize().unwrap();
    let default_backup = std::path::PathBuf::from(format!("{}.v61.bak", canonical.display()));
    std::fs::write(&default_backup, b"older-backup").unwrap();
    let journal_path = std::path::PathBuf::from(format!("{}.migrate-commit", canonical.display()));
    std::fs::write(&journal_path, b"{corrupted-cutover-journal").unwrap();

    let failure =
        dim_app_server::storage::migrate_store_prepare_with_fault(database.clone(), None, None)
            .expect_err("a corrupted cutover journal must fail startup preparation");
    let detail = failure.to_string();
    assert!(
        detail.contains("corrupted migration cutover journal"),
        "corrupted journal failure must report journal corruption: {detail}"
    );

    let note = read_own_startup_failure_note(&canonical);
    assert!(
        note.contains(&format!("Migration error: {detail}")),
        "startup failure note must record the exact corrupted-journal error detail: {note}"
    );
    assert!(
        note.contains("Existing data is still beside the store."),
        "corrupted cutover journal must use the neutral (None, None) fallback text: {note}"
    );
    assert!(
        !note.contains("was left exactly as it was"),
        "corrupted cutover journal must never claim the store was left untouched: {note}"
    );
    assert!(
        !note.contains("The pre-migration copy is kept at"),
        "corrupted cutover journal must not invent a backup path: {note}"
    );
    assert!(
        !note.contains(&default_backup.display().to_string()),
        "corrupted cutover journal must not point to an unrelated default backup: {note}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cutover_failure_with_missing_backup_does_not_claim_store_untouched_or_missing_path() {
    fn fail_after_rename_setup(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "after_rename" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected after_rename setup".into(),
            ));
        }
        Ok(())
    }

    fn fail_after_rename_missing_backup(stage: &str) -> dim_agent_runtime::Result<()> {
        if stage == "after_rename" {
            return Err(dim_agent_runtime::AgentError::Storage(
                "injected after_rename missing backup".into(),
            ));
        }
        Ok(())
    }

    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("dimcode.sqlite");
    make_v61_store(&database, 32).await;
    let canonical = database.canonicalize().unwrap();
    let default_backup = std::path::PathBuf::from(format!("{}.v61.bak", canonical.display()));
    std::fs::write(&default_backup, b"older-backup").unwrap();

    let setup_error = dim_app_server::storage::migrate_store_prepare_with_fault(
        database.clone(),
        Some(fail_after_rename_setup),
        None,
    )
    .expect_err("initial after_rename fault must fail and leave a cutover journal");
    assert!(
        setup_error
            .to_string()
            .contains("injected after_rename setup"),
        "setup failure must come from the injected after_rename fault: {setup_error}"
    );

    let journal_path = std::path::PathBuf::from(format!("{}.migrate-commit", canonical.display()));
    let journal: Value = serde_json::from_slice(
        &std::fs::read(&journal_path).expect("setup must leave the cutover journal on disk"),
    )
    .expect("cutover journal must be valid json");
    let actual_backup = std::path::PathBuf::from(
        journal
            .get("backup")
            .and_then(Value::as_str)
            .expect("cutover journal must record the backup path"),
    );
    assert_ne!(actual_backup, default_backup);
    std::fs::remove_file(&actual_backup).unwrap();

    let failure = dim_app_server::storage::migrate_store_prepare_with_fault(
        database.clone(),
        Some(fail_after_rename_missing_backup),
        None,
    )
    .expect_err("retry after removing the recorded backup must fail at after_rename");
    let detail = failure.to_string();
    assert!(
        detail.contains("injected after_rename missing backup"),
        "retry failure must report the injected fault: {detail}"
    );

    let note = read_own_startup_failure_note(&canonical);
    assert!(
        note.contains(&format!("Migration error: {detail}")),
        "startup failure note must record the exact error detail: {note}"
    );
    assert!(
        !note.contains("injected after_rename setup"),
        "startup failure note must replace the setup failure note: {note}"
    );
    assert!(
        note.contains("Existing data is still beside the store."),
        "missing backup on cutover failure must use the neutral (None, None) fallback text: {note}"
    );
    assert!(
        !note.contains("was left exactly as it was"),
        "missing backup on cutover failure must never claim the store was left untouched: {note}"
    );
    assert!(
        !note.contains("The pre-migration copy is kept at"),
        "missing backup on cutover failure must not point to a nonexistent copy: {note}"
    );
    assert!(
        !note.contains(&actual_backup.display().to_string()),
        "missing backup on cutover failure must not name the deleted backup path: {note}"
    );
    assert!(
        !note.contains(&default_backup.display().to_string()),
        "missing backup on cutover failure must not name an unrelated default backup: {note}"
    );
}

fn read_own_startup_failure_note(database: &std::path::Path) -> String {
    let shared = std::path::PathBuf::from(format!("{}.startup", database.display()));
    assert!(
        !shared.exists(),
        "failed migration must not leave shared startup progress note: {}",
        shared.display()
    );
    let pid = std::process::id();
    let path = std::path::PathBuf::from(format!("{}.startup.failure.{pid}", database.display()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0,
            "per-pid startup failure note must stay private: {}",
            path.display()
        );
    }
    let note = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "failed migration must write per-pid startup failure note at {}: {err}",
            path.display()
        )
    });
    assert_eq!(
        note.lines().next(),
        Some(format!("dimcode-startup-failure v1 pid={pid}").as_str()),
        "per-pid startup failure note must name the failing opener pid: {note}"
    );
    note
}
