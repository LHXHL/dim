use super::*;
use axum::{Json, Router, extract::State, routing::post};
use dim_agent_runtime::{Timeline, TimelineKey, TimelineStore};
use dim_app_server::storage::{SqliteStorage, SqliteTimelineStore};
use rusqlite::{OpenFlags, OptionalExtension};
use rutis::host::CtxHost;
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

const SUMMARIZER: &str = "You summarize a coding session";
const CREDENTIAL: &str = "credential-marker-7f3a";
const SETTING: &str = "settings-marker-91c2";

fn without_array_references(database: &Path) {
    let connection = rusqlite::Connection::open(database).unwrap();
    let records = connection
        .prepare("SELECT session_id,branch_id,sequence,body FROM timeline_events WHERE json_extract(body,'$.encoding')='event'")
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for (session, branch, sequence, body) in records {
        let mut row: Value = serde_json::from_str(&body).unwrap();
        let record = &mut row["record"];
        let inline = |wire: &mut Value| {
            let Some(array) = wire.as_object_mut().unwrap().remove("changes") else {
                return;
            };
            let values = connection
                .prepare("SELECT c.body FROM timeline_array_elements a JOIN timeline_content c ON c.session_id=a.session_id AND c.hash=a.content_ref WHERE a.session_id=?1 AND a.array_id=?2 ORDER BY a.element_index")
                .unwrap()
                .query_map(rusqlite::params![session,array["id"].as_str().unwrap()], |row| row.get::<_,String>(0))
                .unwrap()
                .map(|body| serde_json::from_str::<Value>(&body.unwrap()).unwrap()["value"].clone())
                .collect::<Vec<_>>();
            assert_eq!(values.len() as u64, array["length"].as_u64().unwrap());
            wire["event"]["data"]["changes"] = json!(values);
        };
        inline(record);
        if let Some(trace) = record.get_mut("trace").filter(|trace| !trace.is_null()) {
            inline(&mut trace["original"]);
            for step in trace["steps"].as_array_mut().unwrap() {
                if let Some(result) = step.get_mut("result").filter(|result| !result.is_null()) {
                    inline(result);
                }
            }
        }
        connection.execute("UPDATE timeline_events SET body=?4 WHERE session_id=?1 AND branch_id=?2 AND sequence=?3",rusqlite::params![session,branch,sequence,row.to_string()]).unwrap();
    }
    connection.execute_batch("DELETE FROM timeline_content WHERE kind='array-element'; DROP TABLE timeline_array_elements;").unwrap();
}

#[derive(Default)]
struct Provider {
    requests: AtomicUsize,
}
async fn completion(State(provider): State<Arc<Provider>>, Json(body): Json<Value>) -> String {
    let chunk = |delta: Value, finish: &str| {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"id":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
        )
    };
    if body.to_string().contains(SUMMARIZER) {
        return chunk(json!({"content":"SUMMARY"}), "stop");
    }
    if provider.requests.fetch_add(1, Ordering::SeqCst) == 0 {
        return chunk(
            json!({"tool_calls":[{"index":0,"id":"call-read","type":"function","function":{"name":"read","arguments":"{\"path\":\"note.txt\"}"}}]}),
            "tool_calls",
        );
    }
    chunk(json!({"content":"ok"}), "stop")
}

async fn launch_product(directory: &Path) -> (tokio::process::Child, PathBuf) {
    let socket = directory.join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["--product-home", directory.join("home").to_str().unwrap()])
        .args(["--unix", socket.to_str().unwrap(), "--no-ws"])
        .args(["--home", directory.join("state").to_str().unwrap()])
        .env("HOME", directory)
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    assert!(!line.is_empty(), "server startup failed");
    (child, socket)
}
async fn connect(socket: &Path) -> Client {
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(UnixStream::connect(socket).await.unwrap())),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &client
            .rpc("hello", json!({"protocolVersion":3,"clientKind":"other"}))
            .await,
    );
    client
}
async fn turn(client: &mut Client, sid: &Value, branch: &str, text: &str) -> u64 {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":branch,"text":text}),
            )
            .await,
    );
    idle(client, sid, branch).await
}
async fn idle(client: &mut Client, sid: &Value, branch: &str) -> u64 {
    let idle = client
        .rpc("session.idle", json!({"sessionId":sid,"branchId":branch}))
        .await;
    assert_ok(&idle);
    idle["result"]["sequence"].as_u64().unwrap()
}

async fn export(database: &Path, session: &str) -> std::process::Output {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["--export-timeline", session, "--database"])
        .arg(database)
        .output()
        .await
        .unwrap()
}
async fn exported(database: &Path, session: &str) -> Vec<Value> {
    let output = export(database, session).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
async fn rejected(database: &Path, session: &str) -> String {
    let output = export(database, session).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr).unwrap()
}
async fn stored(database: &Path, session: &str) -> Vec<Value> {
    let db = SqliteStorage::open(database.to_owned()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let branches = store.branches(session).await.unwrap();
    let mut lines: Vec<Value> = branches
        .iter()
        .map(|branch| json!({"kind":"branch","info":branch.info,"head":branch.sequence}))
        .collect();
    for branch in &branches {
        let key = TimelineKey {
            session_id: session.into(),
            branch_id: branch.info.id.clone(),
        };
        let events = if branch.sequence == 0 {
            vec![]
        } else {
            dim_agent_runtime::testing::store_records(store.as_ref(), &key, 1..=branch.sequence)
                .await
                .unwrap()
        };
        for record in events {
            lines.push(
                json!({"kind":"event","branch_id":key.branch_id,"event":record.event,
                "trace":record.trace,"batch_end":record.batch_end}),
            );
        }
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
    lines
}
fn kind(line: &Value) -> String {
    format!(
        "{}/{}",
        line["event"]["type"].as_str().unwrap(),
        line["event"]["name"].as_str().unwrap()
    )
}
fn backup(database: &Path, path: &Path) {
    rusqlite::Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .backup(rusqlite::MAIN_DB, path, rusqlite::backup::NO_PROGRESS)
        .unwrap();
}
fn decode_v62_id(uuid_id: i64, bytes: &[u8]) -> String {
    if uuid_id == 1 {
        let arr: [u8; 16] = bytes.try_into().expect("16-byte canonical UUID");
        uuid::Uuid::from_bytes(arr).to_string()
    } else {
        String::from_utf8(bytes.to_vec()).expect("UTF-8 legacy event id")
    }
}

fn downgrade_v62_to_v61(path: &Path) {
    let connection = rusqlite::Connection::open(path).unwrap();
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
            "SELECT session_id, branch_id, sequence, last_sequence, kind, body, \
                 uuid_id, event_id, context_render, context_state FROM timeline_events",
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
             DROP TABLE IF EXISTS timeline_events;
             CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id));
             CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id));
             CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, event_id TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence));
             CREATE INDEX timeline_events_by_id ON timeline_events(session_id, event_id) WHERE event_id IS NOT NULL;
             CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE kind = 'stop/interrupt' AND json_extract(body, '$.record.event.data.scope') = 'branch';
             CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence) WHERE coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')) IS NOT NULL;
             CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence) WHERE json_extract(body,'$.record.event.data.input_id') IS NOT NULL;
             CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence) WHERE json_type(body,'$.record.event.data.user') IS NOT NULL;
             CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, json_extract(body, '$.record.event.data.submission_id'), sequence) WHERE kind = 'input/message';
             CREATE INDEX timeline_events_turns ON timeline_events(session_id,branch_id,kind,coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')),sequence) WHERE coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')) IS NOT NULL;
             CREATE INDEX timeline_events_scopes ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.scope.kind'),json_extract(body,'$.record.event.data.scope.timeline'),json_extract(body,'$.record.event.data.scope.id'),json_extract(body,'$.record.event.data.status'),sequence) WHERE kind='context/scope';
             CREATE INDEX timeline_events_source_positions ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.epoch'),json_extract(body,'$.record.event.data.current.at.branch'),json_extract(body,'$.record.event.data.current.at.sequence'),sequence) WHERE kind='context-usage/recovered';
             CREATE INDEX timeline_events_context ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1 OR context_state = 1;
             CREATE TABLE timeline_array_elements (session_id TEXT NOT NULL, array_id TEXT NOT NULL, element_index INTEGER NOT NULL CHECK(element_index >= 0), content_ref TEXT NOT NULL, array_length INTEGER, PRIMARY KEY(session_id, array_id, element_index), CHECK((element_index = 0 AND array_length IS NOT NULL AND array_length > 0) OR (element_index > 0 AND array_length IS NULL)));
             CREATE TABLE timeline_output_ids (session_id TEXT NOT NULL,event_id TEXT NOT NULL,branch_id TEXT NOT NULL,physical_sequence INTEGER NOT NULL CHECK(physical_sequence > 0),logical_sequence INTEGER NOT NULL CHECK(logical_sequence >= physical_sequence),PRIMARY KEY(session_id,event_id));
             CREATE INDEX timeline_output_ids_by_position ON timeline_output_ids(session_id,branch_id,physical_sequence,logical_sequence,event_id);
             CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL, physical_sequence INTEGER NOT NULL, property TEXT NOT NULL, partition_key TEXT NOT NULL, UNIQUE(session_id, branch_id, sequence, property));
             CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, sequence);
             CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1');
             CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END;
             CREATE TABLE timeline_text_tails (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, request_id TEXT NOT NULL, tail TEXT NOT NULL, PRIMARY KEY(session_id, branch_id, request_id));",
        )
        .unwrap();
    for (session, hash, kind, body, encoding) in content {
        let body = crate::content_encoding::stored_content_text(body, encoding);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id, hash, kind, body) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![session, hash, kind, body],
            )
            .unwrap();
    }
    for (session, branch, seq, last, kind, body, uuid_id, event_id, render, state) in events {
        let id = event_id.map(|bytes| decode_v62_id(uuid_id, &bytes));
        connection
            .execute(
                "INSERT INTO timeline_events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![session, branch, seq, last, kind, body, id, render, state],
            )
            .unwrap();
    }
    for (session, branch, seq, interpreter, uuid_id, event_id, state) in snapshots {
        let id = decode_v62_id(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_snapshots VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![session, branch, seq, interpreter, id, state],
            )
            .unwrap();
    }
    for (session, uuid_id, event_id, branch, physical, logical) in output_ids {
        let id = decode_v62_id(uuid_id, &event_id);
        connection
            .execute(
                "INSERT INTO timeline_output_ids VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![session, id, branch, physical, logical],
            )
            .unwrap();
    }
    for (session, array_id, element_index, content_ref, array_length) in array_elements {
        connection
            .execute(
                "INSERT INTO timeline_array_elements VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![session, array_id, element_index, content_ref, array_length],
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
             DROP INDEX IF EXISTS agent_sessions_by_leader;
             ALTER TABLE agent_sessions RENAME TO agent_sessions_v68;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
             INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v68;
             DROP TABLE agent_sessions_v68;
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             PRAGMA legacy_alter_table=OFF;
             DROP TABLE plugin_records; DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 61));
             INSERT INTO agent_store_format VALUES (61);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
}

fn changed(database: &Path, path: &Path, sql: &str) {
    std::fs::copy(database, path).unwrap();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}
fn without_origin_column(database: &Path) {
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TEMP TABLE sessions_rows AS SELECT * FROM agent_sessions;
             DROP TABLE agent_sessions;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id));
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             INSERT INTO agent_sessions(session_id, config, created_at_ms, leader_session_id) SELECT session_id, config, created_at_ms, leader_session_id FROM sessions_rows;
             DROP TABLE sessions_rows;",
        )
        .unwrap();
}

fn without_switch_columns(database: &Path) {
    let connection = rusqlite::Connection::open(database).unwrap();
    let indexes: Vec<String> = connection
        .prepare(
            "SELECT sql FROM sqlite_master WHERE type='index' AND tbl_name='timeline_events' \
             AND name NOT IN ('timeline_events_render', 'timeline_events_state', \
             'timeline_events_context', 'timeline_events_positions') AND sql IS NOT NULL",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TEMP TABLE events_rows AS SELECT session_id, branch_id, sequence, last_sequence, kind, body, event_id FROM timeline_events;
             DROP TABLE timeline_events;
             CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id));
             INSERT INTO timeline_events SELECT * FROM events_rows;
             DROP TABLE events_rows;",
        )
        .unwrap();
    for index in indexes {
        connection.execute_batch(&index).unwrap();
    }
}

fn without_v26_columns(database: &Path) {
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TEMP TABLE agents_rows AS SELECT * FROM agents;
             DROP TABLE agents;
             CREATE TABLE agents(agent_id TEXT PRIMARY KEY, profile TEXT NOT NULL, is_default INTEGER NOT NULL CHECK(is_default IN (0, 1)));
             CREATE UNIQUE INDEX agents_default_unique ON agents(is_default) WHERE is_default = 1;
             INSERT INTO agents(agent_id, profile, is_default) SELECT agent_id, profile, is_default FROM agents_rows;
             DROP TABLE agents_rows;
             CREATE TEMP TABLE sessions_rows AS SELECT * FROM agent_sessions;
             DROP TABLE agent_sessions;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0));
             INSERT INTO agent_sessions(session_id, config, created_at_ms) SELECT session_id, config, created_at_ms FROM sessions_rows;
             DROP TABLE sessions_rows;",
        )
        .unwrap();
}

fn without_v38_protocol(database: &Path) {
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TEMP TABLE session_owners_rows AS SELECT * FROM session_owners;
             DROP TABLE session_owners;
             CREATE TABLE session_owners(session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id), agent_id TEXT NOT NULL REFERENCES agents(agent_id), protocol_version INTEGER NOT NULL CHECK(protocol_version IN (1, 2, 3)));
             INSERT INTO session_owners SELECT * FROM session_owners_rows;
             DROP TABLE session_owners_rows;
             CREATE INDEX session_owners_by_agent ON session_owners(agent_id, protocol_version, session_id);",
        )
        .unwrap();
}
fn without_automation_origin(database: &Path) {
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TEMP TABLE sessions_rows AS SELECT * FROM agent_sessions;
             DROP TABLE agent_sessions;
             CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown')));
             CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
             INSERT INTO agent_sessions(session_id, config, created_at_ms, leader_session_id, origin) SELECT session_id, config, created_at_ms, leader_session_id, origin FROM sessions_rows;
             DROP TABLE sessions_rows;",
        )
        .unwrap();
}
fn marker(database: &Path) -> i64 {
    rusqlite::Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT version FROM agent_store_format", [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeline_export_reads_a_live_product_home_and_its_copies() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Arc::new(Provider::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = PathBuf::from("/tmp")
            .join(format!("dim-export-{}", uuid::Uuid::new_v4().simple()));
        for path in ["home", "work", "copies"] {
            std::fs::create_dir_all(directory.join(path)).unwrap();
        }
        std::fs::set_permissions(directory.join("home"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(directory.join("work/note.txt"), "note contents\n".repeat(120)).unwrap();
        let database = directory.join("state/dimcode.sqlite");
        let (mut daemon, socket) = launch_product(&directory).await;
        let mut client = connect(&socket).await;

        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384);
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","displayName":"Window","connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),"auth":{"type":"bearer"},"credential":{"action":"set","value":CREDENTIAL}},"models":[{"modelId":"small","displayName":"small","status":"active","capabilities":capabilities}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc("provider.select", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","modelId":"small"}))
                .await,
        );
        let catalog = client.rpc("mcp.catalog", json!({})).await;
        assert_ok(&catalog);
        assert_ok(&client.rpc("mcp.save", json!({"source":"user","id":"marker",
            "expectedVersion":catalog["result"]["userRevision"],
            "configuration":{"command":"never-run-this-test-command","env":{"TOKEN":SETTING},"enabled":false}})).await);

        let created = client
            .rpc("session.create", json!({"cwd":directory.join("work"),"tools":["read","branch"]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        let session = sid.as_str().unwrap().to_owned();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        turn(&mut client, &sid, "main", "read the note").await;
        turn(&mut client, &sid, "main", &format!("large {}", "x".repeat(2400))).await;
        turn(&mut client, &sid, "main", "small").await;
        let compacted = client
            .rpc("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&compacted);
        assert_eq!(compacted["result"]["status"], "completed", "{compacted}");
        let at = idle(&mut client, &sid, "main").await;
        let branched = client
            .rpc(
                "session.branch_create",
                json!({"sessionId":sid,"parentBranchId":"main","at":at,"prompt":"child"}),
            )
            .await;
        assert_ok(&branched);
        let child = branched["result"]["branch"]["branchId"].as_str().unwrap().to_owned();
        idle(&mut client, &sid, &child).await;
        for branch in ["main", child.as_str()] {
            assert_ok(
                &client
                    .rpc("session.context.usage", json!({"sessionId":sid,"branchId":branch}))
                    .await,
            );
        }

        let copy = directory.join("copies/backup.sqlite");
        backup(&database, &copy);
        let live = exported(&database, &session).await;
        assert_eq!(exported(&copy, &session).await, live);
        let text = live.iter().map(Value::to_string).collect::<String>();
        assert!(!text.contains(CREDENTIAL) && !text.contains(SETTING));
        assert!(rejected(&database, "missing-session").await.contains("Session missing-session is not in"));

        assert_eq!(
            live[0],
            json!({"kind":"header","export":1,"session_id":session,"store_format":dim_app_server::storage::STORE_FORMAT,"sensitive":true})
        );
        let branches: Vec<_> = live.iter().filter(|line| line["kind"] == "branch").collect();
        assert_eq!(branches.len(), 2);
        let info = &branches[0]["info"];
        assert_eq!((&info["id"], &info["parent"]), (&json!(child), &json!("main")));
        assert!(info["branch_point"].is_u64() && info["create_anchor"].as_u64() > Some(at));
        assert_eq!(branches[1]["info"], json!({"id":"main"}));
        let events: Vec<_> = live.iter().filter(|line| line["kind"] == "event").collect();
        assert_eq!(
            live.last().unwrap(),
            &json!({"kind":"end","branches":2,"events":events.len()})
        );
        assert_eq!(live.len(), 1 + branches.len() + events.len() + 1);
        for branch in &branches {
            let id = &branch["info"]["id"];
            let sequences: Vec<_> = events
                .iter()
                .filter(|line| &line["branch_id"] == id)
                .map(|line| line["event"]["sequence"].as_u64().unwrap())
                .collect();
            assert_eq!(sequences, (1..=branch["head"].as_u64().unwrap()).collect::<Vec<_>>());
        }
        let main: Vec<_> = events.iter().filter(|line| line["branch_id"] == "main").collect();
        for expected in ["model/call", "step/tool-use", "step/tool-result", "branch/create"] {
            assert!(main.iter().any(|line| kind(line) == expected), "{expected}");
        }
        assert!(main.iter().any(|line| kind(line) == "context/compaction"
            && line["event"]["data"]["status"] == "completed"));
        let create = main
            .iter()
            .find(|line| line["event"]["sequence"] == branches[0]["info"]["create_anchor"])
            .unwrap();
        assert_eq!(kind(create), "branch/create");
        assert_eq!(create["event"]["data"]["branch"], child);
        assert!(events.iter().any(|line| line["branch_id"] == child && kind(line) == "model/call"));

        assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
        assert!(daemon.wait().await.unwrap().success());
        let bytes = std::fs::read(&database).unwrap();
        let stopped = exported(&database, &session).await;
        assert_eq!(std::fs::read(&database).unwrap(), bytes);
        assert_eq!(stopped[0], live[0]);
        assert!(stopped.len() >= live.len() + 2);
        for event in &events {
            assert_eq!(
                stopped.iter().find(|line| line["kind"] == "event"
                    && line["event"]["id"] == event["event"]["id"]),
                Some(*event),
                "stopping the daemon preserves every exported fact"
            );
        }
        let readonly = OpenFlags::SQLITE_OPEN_READ_ONLY;
        let stored_markers: (i64, i64) =
            rusqlite::Connection::open_with_flags(&database, readonly)
            .unwrap()
            .query_row(
                "SELECT (SELECT count(*) FROM providers WHERE record LIKE ?1), (SELECT count(*) FROM settings_documents WHERE document LIKE ?2)",
                [format!("%{CREDENTIAL}%"), format!("%{SETTING}%")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored_markers, (1, 1));

        let readonly = directory.join("copies/readonly.sqlite");
        std::fs::copy(&database, &readonly).unwrap();
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(exported(&readonly, &session).await, stopped);

        let damaged = directory.join("copies/damaged.sqlite");
        std::fs::copy(&database, &damaged).unwrap();
        let connection = rusqlite::Connection::open(&damaged).unwrap();
        assert!(
            connection
                .execute(
                    "UPDATE timeline_content SET body = 'unreadable request body' \
                     WHERE session_id = ?1 AND kind = 'node'",
                    [&session],
                )
                .unwrap()
                > 0
        );
        drop(connection);
        let failed = export(&damaged, &session).await;
        assert_eq!(failed.status.code(), Some(1));
        assert!(String::from_utf8(failed.stderr).unwrap().contains("request content hash mismatch"));
        let partial: Vec<Value> = String::from_utf8(failed.stdout).unwrap().lines()
            .map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(partial[0]["kind"], "header");
        assert!(partial.iter().all(|line| line["kind"] != "end"));

        let v61 = directory.join("copies/v61.sqlite");
        std::fs::copy(&database, &v61).unwrap();
        downgrade_v62_to_v61(&v61);
        let bytes = std::fs::read(&v61).unwrap();
        let read = exported(&v61, &session).await;
        assert_eq!(read[0]["store_format"], 61, "v61");
        assert_eq!(read[1..], stopped[1..], "v61");
        assert_eq!(std::fs::read(&v61).unwrap(), bytes, "v61");
        assert_eq!(marker(&v61), 61, "v61");

        let v60 = directory.join("copies/v60.sqlite");
        changed(
            &v61,
            &v60,
            "CREATE INDEX timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start';
             CREATE INDEX timeline_events_positions ON timeline_events(session_id, branch_id, kind, sequence) WHERE kind IN ('turn/start', 'context/compaction-start', 'context/compaction');
             DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 60));
             INSERT INTO agent_store_format VALUES (60);",
        );
        let bytes = std::fs::read(&v60).unwrap();
        let read = exported(&v60, &session).await;
        assert_eq!(read[0]["store_format"], 60, "v60");
        assert_eq!(read[1..], stopped[1..], "v60");
        assert_eq!(std::fs::read(&v60).unwrap(), bytes, "v60");
        assert_eq!(marker(&v60), 60, "v60");

        for (version, dropped, end_index) in [
            (13, "DROP TABLE session_file_owners; DROP TABLE session_files; DROP TABLE session_metadata;", true),
            (17, "", true),
            (19, "", true),
            (21, "", true),
            (22, "", true),
            (23, "", true),
            (24, "", true),
            (25, "", false),
            (26, "", false),
            (27, "", false),
            (28, "", false),
            (29, "", false),
            (30, "", false),
            (31, "", false),
            (32, "", false),
            (33, "", false),
            (34, "", false),
            (35, "", false),
            (36, "", false),
            (37, "", false),
            (38, "", false),
            (39, "", false),
            (40, "", false),
            (41, "", false),
            (42, "", false),
            (43, "", false),
            (44, "", false),
            (45, "", false),
            (46, "", false),
        ] {
            let older = directory.join(format!("copies/v{version}.sqlite"));
            let catalog = if version < 23 {
                "DROP TABLE session_catalog;"
            } else {
                "DROP INDEX session_catalog_by_workspace;"
            };
            let grants = if version < 28 {
                "DROP TABLE session_grants;"
            } else {
                ""
            };
            let output = if version < 29 {
                "DROP TABLE session_output_owners;"
            } else {
                ""
            };
            let end_index = if end_index {
                "CREATE INDEX timeline_events_by_end ON timeline_events(session_id, branch_id, last_sequence, sequence);"
            } else {
                ""
            };
            let legacy = if version >= 31 {
                "CREATE INDEX timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start'; CREATE INDEX timeline_events_positions ON timeline_events(session_id, branch_id, kind, sequence) WHERE kind IN ('turn/start', 'context/compaction-start', 'context/compaction');"
            } else {
                "CREATE INDEX timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start';"
            };
            let worktrees = if version < 33 {
                "DROP TABLE session_worktrees; DROP TABLE worktree_directories;"
            } else {
                ""
            };
            let worktree_time = if (33..45).contains(&version) {
                "ALTER TABLE worktree_directories DROP COLUMN last_used_at_ms;"
            } else {
                ""
            };
            let worktree_source = if (33..55).contains(&version) {
                "DROP INDEX session_worktrees_origins; ALTER TABLE session_worktrees DROP COLUMN source_cwd;"
            } else {
                ""
            };
            let submission = if version < 35 {
                "DROP INDEX timeline_input_submissions;"
            } else {
                ""
            };
            let members = if version < 37 {
                "DROP TABLE timeline_member_roots; DROP TABLE timeline_member_origins; DROP TABLE timeline_member_terminals; DROP TABLE timeline_member_nodes;"
            } else {
                ""
            };
            let text = if version < 36 { "
                DROP INDEX timeline_events_requests;
                DROP INDEX timeline_events_inputs;
                DROP INDEX timeline_events_users;
                DROP TRIGGER timeline_text_delete;
                DROP TABLE timeline_text;
                DROP TABLE timeline_text_fts;
                DROP TABLE timeline_text_tails;"
            } else if version < 38 { "
                DROP INDEX timeline_events_requests;
                DROP INDEX timeline_events_inputs;
                DROP INDEX timeline_events_users;
                CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence);
                CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence);
                CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence);"
            } else {""};
            let identities = if version < 40 {
                "DROP TABLE timeline_output_ids; DROP INDEX timeline_events_turns; DROP INDEX timeline_events_scopes; DROP INDEX timeline_events_source_positions;"
            } else { "" };
            changed(&v61, &older, &format!("{catalog} {grants} {output} {dropped} {end_index} {legacy} {worktrees} {worktree_time} {worktree_source} {submission} {members} {text}
                {identities}
                DROP TABLE provider_name_keys; DROP TABLE provider_names; DROP TABLE provider_model_state;
                DROP TABLE provider_bases; DROP TABLE provider_sources;
                DROP TABLE provider_models;

                DROP TABLE provider_catalog_revision;
                DROP TABLE provider_bundle;
                DROP INDEX timeline_events_branch_interrupts;
                DROP TABLE IF EXISTS session_launch_keys; DROP TABLE agent_store_format;
                CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {version}));
                INSERT INTO agent_store_format VALUES ({version});"));
            if version < 39 { without_array_references(&older); }
            if version < 31 {
                without_switch_columns(&older);
            } else if version == 31 {
                rusqlite::Connection::open(&older).unwrap().execute_batch(
                    "DROP INDEX timeline_events_context;
                     CREATE INDEX timeline_events_render ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1;
                     CREATE INDEX timeline_events_state ON timeline_events(session_id, branch_id, sequence) WHERE context_state = 1;"
                ).unwrap();
            }
            if version < 30 {
                without_origin_column(&older);
            } else if version < 42 {
                without_automation_origin(&older);
            }
            if version < 27 {
                without_v26_columns(&older);
            }
            if version < 41 {
                without_v38_protocol(&older);
            }
            let bytes = std::fs::read(&older).unwrap();
            let read = exported(&older, &session).await;
            assert_eq!(read[0]["store_format"], version, "v{version}");
            assert_eq!(read[1..], stopped[1..], "v{version}");
            assert_eq!(std::fs::read(&older).unwrap(), bytes, "v{version}");
            assert_eq!(marker(&older), version, "v{version}");
        }

        let future = dim_app_server::storage::STORE_FORMAT + 1;
        for (name, sql) in [
            ("newer.sqlite", format!("DROP TABLE IF EXISTS session_launch_keys; DROP TABLE agent_store_format;
                CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
                INSERT INTO agent_store_format VALUES ({future});")),
            ("changed.sqlite", "CREATE TABLE extra (id TEXT)".into()),
        ] {
            let path = directory.join("copies").join(name);
            changed(&database, &path, &sql);
            let bytes = std::fs::read(&path).unwrap();
            assert!(rejected(&path, &session).await.contains("unsupported Timeline storage format"), "{name}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
        }
        assert!(rejected(&directory.join("copies/absent.sqlite"), &session).await.contains("No dimcode database at"));

        assert_eq!(stopped[1..stopped.len() - 1], stored(&database, &session).await[..]);
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

struct TagInput {
    timeline: rutis::host::Key<Timeline>,
}
impl TagInput {
    fn new(names: &dim_agent_runtime::Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            timeline: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for TagInput {
    fn name(&self) -> &str {
        "TagInput"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.timeline.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            dim_agent_runtime::testing::timeline_before(
                &timeline,
                ctx,
                "tag-input",
                &["input/message"],
                |mut draft| {
                    draft.tags.get_or_insert_default().push("tagged".into());
                    Ok(draft)
                },
            )?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeline_export_carries_before_traces() {
    let home = PathBuf::from("/tmp").join(format!("dim-export-{}", uuid::Uuid::new_v4().simple()));
    let database = home.join("dimcode.sqlite");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    builder.require_feature(
        Feature::new("TagInput").branch("TagInput", |names| Ok(Box::new(TagInput::new(names)?))),
    );
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(home.join("server.sock")),
            database_path: Some(database.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].clone();
    let session = sid.as_str().unwrap().to_owned();
    turn(&mut client, &sid, "main", "hello").await;

    let live = exported(&database, &session).await;
    let inputs: Vec<_> = live
        .iter()
        .filter(|line| line["kind"] == "event" && kind(line) == "input/message")
        .collect();
    assert!(!inputs.is_empty());
    for line in inputs {
        let event_id = &line["event"]["id"];
        assert_eq!(line["event"]["tags"], json!(["tagged"]));
        assert_eq!(line["trace"]["event_id"], *event_id);
        assert!(line["trace"]["original"].get("tags").is_none());
        assert_eq!(line["trace"]["steps"][0]["handler"], "tag-input");
    }
    server.shutdown();
    server.join().await.unwrap();
    let stopped = exported(&database, &session).await;
    assert_eq!(stopped[2], live[2]);
    assert_eq!(
        stopped[1..stopped.len() - 1],
        stored(&database, &session).await[..]
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn exports_reject_missing_sequences_and_inconsistent_batches_across_pages() {
    let directory =
        std::env::temp_dir().join(format!("dim-export-completeness-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let database = directory.join("source.sqlite");
    let db = SqliteStorage::open(database.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("export", &dim_agent_runtime::SessionConfig::default())
        .await
        .unwrap();
    let timeline = Timeline::new(
        rutis::Ctx::root().unwrap(),
        TimelineKey {
            session_id: "export".into(),
            branch_id: "main".into(),
        },
        vec![],
        store.clone(),
    );
    timeline
        .append_batch(
            (1..=300)
                .map(|n| {
                    EventKind::Extension(
                        dim_agent_types::ExtensionEvent::new("export", "fact", json!({"n":n}))
                            .unwrap(),
                    )
                    .into()
                })
                .collect(),
        )
        .unwrap();
    dim_agent_runtime::core::close_timeline(&timeline)
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();
    assert_eq!(
        exported(&database, "export").await.last().unwrap()["events"],
        300
    );
    for (name, sql) in [
        ("gap", "DELETE FROM timeline_events WHERE sequence=2"),
        ("tail", "DELETE FROM timeline_events WHERE sequence=300"),
        ("page-gap", "DELETE FROM timeline_events WHERE sequence=257"),
        (
            "batch",
            "UPDATE timeline_events SET body=json_set(body,'$.record.batch_end',299) WHERE sequence=257",
        ),
        (
            "terminal",
            "UPDATE timeline_events SET body=json_set(body,'$.record.batch_end',301) WHERE sequence=300",
        ),
    ] {
        let copy = directory.join(format!("{name}.sqlite"));
        std::fs::copy(&database, &copy).unwrap();
        let connection = rusqlite::Connection::open(&copy).unwrap();
        assert_eq!(connection.execute(sql, []).unwrap(), 1);
        drop(connection);
        let failed = export(&copy, "export").await;
        assert_eq!(
            failed.status.code(),
            Some(1),
            "{name}: {}",
            String::from_utf8_lossy(&failed.stderr)
        );
        let partial: Vec<Value> = String::from_utf8(failed.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(partial.iter().all(|line| line["kind"] != "end"), "{name}");
    }
    std::fs::remove_dir_all(directory).unwrap();
}
