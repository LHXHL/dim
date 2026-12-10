use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_runtime::*;
use dim_agent_types::*;
use dim_app_server::storage::{SessionStore, SqliteStorage, SqliteTimelineStore};
use rusqlite::Connection;
use rutis::host::CtxHost;
use std::{path::PathBuf, sync::Arc, time::Duration};

struct Database(PathBuf);
impl Database {
    fn new() -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/fork-delete-dedup-flow")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory.join("dimcode.sqlite"))
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn key(session: &str, branch: &str) -> TimelineKey {
    TimelineKey {
        session_id: session.into(),
        branch_id: branch.into(),
    }
}
fn record(sequence: u64, kind: EventKind) -> StoredEvent {
    StoredEvent {
        event: Arc::new(AgentEvent {
            id: format!("event-{sequence}"),
            sequence,
            create_at: 1000 + sequence,
            tags: Some(vec!["stored".into()]),
            parent_call_id: None,
            kind,
        }),
        trace: None,
        batch_end: sequence,
    }
}
fn delta(sequence: u64, request: &str, text: &str, create_at: u64) -> StoredEvent {
    let mut entry = record(
        sequence,
        EventKind::Text(DeltaData {
            turn_id: "turn".into(),
            request_id: request.into(),
            delta: text.into(),
        }),
    );
    Arc::make_mut(&mut entry.event).create_at = create_at;
    entry
}
async fn append(
    store: &SqliteTimelineStore,
    key: TimelineKey,
    records: Vec<StoredEvent>,
) -> Result<()> {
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
        .unwrap()
        .unwrap()
}

const TIMELINE_TABLES: &[&str] = &[
    "timeline_output_ids",
    "timeline_member_roots",
    "timeline_member_origins",
    "timeline_member_terminals",
    "timeline_member_nodes",
    "timeline_text",
    "timeline_text_watermarks",
    "timeline_snapshots",
    "timeline_events",
    "timeline_content",
    "timeline_array_elements",
];

const COPIED_TABLES: &[&str] = &[
    "timeline_output_ids",
    "timeline_member_roots",
    "timeline_member_origins",
    "timeline_member_terminals",
    "timeline_member_nodes",
    "timeline_snapshots",
    "timeline_events",
    "timeline_content",
    "timeline_array_elements",
];

fn table_rows(connection: &Connection, table: &str, session: &str, through: u64) -> Vec<String> {
    let sql = match table {
        "timeline_member_nodes" => {
            "SELECT n.sequence || ':' || n.height || ':' || IFNULL(le.sequence,-1) || ':' || IFNULL(ri.sequence,-1) \
             FROM timeline_member_nodes n \
             LEFT JOIN timeline_member_nodes le ON le.id=n.left_id \
             LEFT JOIN timeline_member_nodes ri ON ri.id=n.right_id \
             WHERE n.session_id=?1 ORDER BY 1"
                .into()
        }
        "timeline_member_roots" => {
            "SELECT branch_id || ':' || index_id || ':' || hex(group_key) || ':' || sequence || ':' || \
             IFNULL((SELECT sequence FROM timeline_member_nodes WHERE id=timeline_member_roots.root_id),-1) \
             FROM timeline_member_roots WHERE session_id=?1 ORDER BY 1"
                .into()
        }
        _ => {
            let columns = connection
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let projection = columns
                .iter()
                .filter(|column| column.as_str() != "session_id" && column.as_str() != "id")
                .map(|column| format!("quote({column})"))
                .collect::<Vec<_>>()
                .join("||':'||");
            let bound = if table == "timeline_events" {
                format!(" AND sequence<={through}")
            } else {
                String::new()
            };
            format!("SELECT {projection} FROM {table} WHERE session_id=?1{bound} ORDER BY 1")
        }
    };
    connection
        .prepare(&sql)
        .unwrap()
        .query_map([session], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn call(sequence: u64) -> StoredEvent {
    record(
        sequence,
        EventKind::ModelCall(ModelCallData {
            turn_id: "turn".into(),
            request_id: format!("call-{sequence}"),
            request: Arc::new(ModelRequest::new(
                "mock",
                "test",
                vec![
                    Message::text(Role::User, "one"),
                    Message::text(Role::User, "two"),
                ],
            )),
            configuration: None,
            prompt: None,
            failure_chain: None,
        }),
    )
}

fn array_row(sequence: u64) -> StoredEvent {
    let changes: Vec<serde_json::Value> = (0..12)
        .map(|index| serde_json::json!({"index": index, "blob": "z".repeat(512)}))
        .collect();
    record(
        sequence,
        EventKind::Extension(
            ExtensionEvent::new("rows", "array", serde_json::json!({"changes": changes})).unwrap(),
        ),
    )
}

struct SourceFixture {
    _database: Database,
    db: Arc<SqliteStorage>,
    sessions: SessionStore,
    _store: Arc<SqliteTimelineStore>,
}
async fn build_source() -> SourceFixture {
    let database = Database::new();
    let root = rutis::Ctx::root().unwrap();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory])))
        .await
        .unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), root, 0);
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("source", &SessionConfig::default())
        .await
        .unwrap();
    for sequence in 1..=601u64 {
        let event = if sequence == 201 {
            delta(sequence, "long", "coral-", 220_100)
        } else if sequence == 256 {
            delta(sequence, "long", "reef-", 225_600)
        } else if sequence == 301 {
            delta(sequence, "long", "wreath ", 230_100)
        } else if sequence == 512 {
            delta(sequence, "long", "anemone", 251_200)
        } else if sequence == 601 {
            delta(sequence, "long", "tail-end", 260_100)
        } else if sequence == 255 {
            record(
                sequence,
                EventKind::InputMessage(InputMessageData::text("pin this", None)),
            )
        } else if sequence == 257 {
            record(
                sequence,
                EventKind::InputConsumed(InputConsumedData {
                    input_id: "event-255".into(),
                }),
            )
        } else if sequence == 258 {
            call(sequence)
        } else if sequence == 400 {
            array_row(sequence)
        } else {
            delta(
                sequence,
                &format!("fill-{sequence}"),
                &format!("filler-alpha-{sequence:03} "),
                1000 + sequence,
            )
        };
        append(&store, key("source", "main"), vec![event])
            .await
            .unwrap();
        if matches!(sequence, 255 | 400) {
            store
                .save_snapshot(
                    &key("source", "main"),
                    RecoverySnapshot {
                        sequence,
                        event_id: format!("event-{sequence}"),
                        interpreter: "dim/context-projection/v4".into(),
                        state: "state".into(),
                    },
                )
                .await
                .unwrap();
        }
    }
    SourceFixture {
        _database: database,
        db,
        sessions,
        _store: store,
    }
}

#[tokio::test]
async fn a_fork_copies_chunked_rows_identically_and_seeds_the_watermark() {
    let fixture = build_source().await;
    let connection = Connection::open(&fixture._database.0).unwrap();
    let physical: Vec<i64> = connection
        .prepare("SELECT sequence FROM timeline_events WHERE session_id='source' AND branch_id='main' ORDER BY sequence")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        physical.len(),
        601,
        "each append must stay its own physical row so the copy's 256-row chunks cut at known sequences; deltas of one request merge only within 1000 ms of the row's start"
    );

    let config = fixture
        .sessions
        .session_config_text("source")
        .await
        .unwrap()
        .unwrap();
    fixture
        .sessions
        .fork_session("source", "fork", 601, &config)
        .await
        .unwrap();

    for table in COPIED_TABLES {
        assert_eq!(
            table_rows(&connection, table, "fork", 601),
            table_rows(&connection, table, "source", 601),
            "{table} must be copied row for row through the cut; member rows compare by the values their ids stand for"
        );
    }
    assert!(
        !table_rows(&connection, "timeline_array_elements", "source", 601).is_empty(),
        "changes over 4096 bytes must externalize to array elements"
    );
    let forked_extra: Vec<String> = connection
        .prepare("SELECT sequence || ':' || kind FROM timeline_events WHERE session_id='fork' AND sequence>601 ORDER BY sequence")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(forked_extra, ["602:session/forked"]);
    let watermarks: Vec<String> = connection
        .prepare("SELECT branch_id || ':' || indexed_through FROM timeline_text_watermarks WHERE session_id='fork' ORDER BY 1")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(watermarks, ["main:0"], "the fork seeds an empty text index");

    drop(connection);
    fixture.db.close().await.unwrap();
}

#[tokio::test]
async fn a_plain_fork_skips_the_snapshot_copy_and_a_delete_leaves_no_timeline_rows() {
    let fixture = build_plain().await;
    let connection = Connection::open(&fixture._database.0).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM timeline_snapshots WHERE session_id='plain'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0,
        "the plain fixture has no snapshots"
    );
    let config = fixture
        .sessions
        .session_config_text("plain")
        .await
        .unwrap()
        .unwrap();
    fixture
        .sessions
        .fork_session("plain", "plain-fork", 256, &config)
        .await
        .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM timeline_snapshots WHERE session_id='plain-fork'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0,
        "the no-snapshot fork copies no snapshots"
    );
    for session in ["plain", "plain-fork"] {
        assert!(fixture.sessions.delete_session(session).await.unwrap());
        for table in TIMELINE_TABLES {
            let remaining: i64 = connection
                .prepare(&format!("SELECT count(*) FROM {table} WHERE session_id=?1"))
                .unwrap()
                .query_row([session], |row| row.get(0))
                .unwrap();
            assert_eq!(
                remaining, 0,
                "{table} must be empty after deleting {session}"
            );
        }
    }
    drop(connection);
    fixture.db.close().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_fork_cleanup_and_retry_match_a_fresh_fork() {
    let fixture = build_source().await;
    let connection = Connection::open(&fixture._database.0).unwrap();
    let config = fixture
        .sessions
        .session_config_text("source")
        .await
        .unwrap()
        .unwrap();
    fixture
        .sessions
        .fork_session("source", "reference", 601, &config)
        .await
        .unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_fork_chunk BEFORE INSERT ON timeline_events \
             WHEN NEW.session_id='fork' AND NEW.sequence>256 \
             BEGIN SELECT RAISE(ABORT, 'injected fork failure'); END",
        )
        .unwrap();
    let failed = fixture
        .sessions
        .fork_session("source", "fork", 601, &config)
        .await;
    assert!(matches!(failed, Err(AgentError::Storage(_))), "{failed:?}");
    connection
        .execute_batch("DROP TRIGGER fail_fork_chunk")
        .unwrap();
    for table in TIMELINE_TABLES {
        let remaining: i64 = connection
            .prepare(&format!(
                "SELECT count(*) FROM {table} WHERE session_id='fork'"
            ))
            .unwrap()
            .query_row([], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 0, "{table} must be empty after the cleanup");
    }
    fixture
        .sessions
        .fork_session("source", "fork", 601, &config)
        .await
        .unwrap();
    for table in COPIED_TABLES {
        assert_eq!(
            table_rows(&connection, table, "fork", 601),
            table_rows(&connection, table, "reference", 601),
            "{table} must match a fork that was never interrupted"
        );
    }
    let watermarks: Vec<String> = connection
        .prepare("SELECT branch_id || ':' || indexed_through FROM timeline_text_watermarks WHERE session_id='fork' ORDER BY 1")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(watermarks, ["main:0"]);
    drop(connection);
    fixture.db.close().await.unwrap();
}

struct PlainFixture {
    _database: Database,
    db: Arc<SqliteStorage>,
    sessions: SessionStore,
    _store: Arc<SqliteTimelineStore>,
}
async fn build_plain() -> PlainFixture {
    let database = Database::new();
    let root = rutis::Ctx::root().unwrap();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory])))
        .await
        .unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let sessions = SessionStore::new(db.clone(), root, 0);
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("plain", &SessionConfig::default())
        .await
        .unwrap();
    for sequence in 1..=256u64 {
        append(
            &store,
            key("plain", "main"),
            vec![delta(
                sequence,
                &format!("plain-{sequence}"),
                &format!("plain-beta-{sequence:03} "),
                1000 + sequence,
            )],
        )
        .await
        .unwrap();
    }
    PlainFixture {
        _database: database,
        db,
        sessions,
        _store: store,
    }
}
