use super::*;

const MEMBER_NODE_SESSION_INDEX: &str =
    "CREATE INDEX timeline_member_nodes_by_session ON timeline_member_nodes(session_id)";
const MEMBER_TABLES: [&str; 4] = [
    "timeline_member_nodes",
    "timeline_member_roots",
    "timeline_member_origins",
    "timeline_member_terminals",
];

fn session_rows(connection: &Connection, table: &str, session: &str) -> Vec<String> {
    let mut query = connection
        .prepare(&format!("SELECT * FROM {table} WHERE session_id=?1"))
        .unwrap();
    let columns = query.column_count();
    let mut rows: Vec<String> = query
        .query_map([session], |row| {
            (0..columns)
                .map(|index| {
                    row.get::<_, rusqlite::types::Value>(index)
                        .map(|value| format!("{value:?}"))
                })
                .collect::<rusqlite::Result<Vec<_>>>()
                .map(|values| values.join("|"))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    rows.sort();
    rows
}

fn member_rows(connection: &Connection, session: &str) -> Vec<(&'static str, Vec<String>)> {
    MEMBER_TABLES
        .iter()
        .map(|table| (*table, session_rows(connection, table, session)))
        .collect()
}

fn member_node_delete_plan(connection: &Connection) -> Vec<String> {
    connection
        .prepare(
            "EXPLAIN QUERY PLAN DELETE FROM timeline_member_nodes WHERE rowid IN \
             (SELECT rowid FROM timeline_member_nodes WHERE session_id=?1 LIMIT 256)",
        )
        .unwrap()
        .query_map(["session"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn as_previous_format(connection: &Connection) {
    connection
        .execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP INDEX timeline_member_nodes_by_session;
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
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 63));
             INSERT INTO agent_store_format VALUES (63);
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
}

fn marker_text(sql: &str, version: u32) -> String {
    let text = sql
        .replace(
            &format!("(version = {STORE_FORMAT})"),
            &format!("(version = {version})"),
        )
        .replace("(version = 63)", &format!("(version = {version})"));
    if text.starts_with("CREATE TABLE session_grants ") {
        return if version < STORE_FORMAT {
            text.replace(
                "PRIMARY KEY (session_id, path, kind)",
                "PRIMARY KEY (session_id, path)",
            )
        } else {
            text.replace(
                "PRIMARY KEY (session_id, path)",
                "PRIMARY KEY (session_id, path, kind)",
            )
        };
    }
    if text.starts_with("CREATE TABLE agent_sessions ") {
        let suffix =
            ", archived_at_ms INTEGER CHECK (archived_at_ms IS NULL OR archived_at_ms >= 0)";
        return if version < STORE_FORMAT {
            text.replace(suffix, "")
        } else if text.contains(suffix) {
            text
        } else {
            format!("{}{suffix})", &text[..text.len() - 1])
        };
    }
    text
}

async fn member_session(store: &SqliteTimelineStore, session: &str, inputs: u64) {
    store
        .create_session(session, &SessionConfig::default())
        .await
        .unwrap();
    let records = (1..=inputs)
        .map(|sequence| {
            record(
                sequence,
                EventKind::InputMessage(InputMessageData::text(
                    format!("message {sequence}").as_str(),
                    None,
                )),
            )
        })
        .collect();
    append(store, key(session, "main"), records).await.unwrap();
}

#[tokio::test]
async fn a_new_store_creates_the_member_node_session_index() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(marker(&connection), [i64::from(STORE_FORMAT)]);
    assert!(
        indexed(&connection, "timeline_member_nodes_by_session"),
        "a new store creates the index"
    );
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_index_info('timeline_member_nodes_by_session')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(columns, ["session_id"]);
    let plan = member_node_delete_plan(&connection);
    assert!(
        plan.iter().any(|step| step
            .contains("USING COVERING INDEX timeline_member_nodes_by_session (session_id=?)")),
        "the delete's lookup answers from the index: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step.contains("SCAN timeline_member_nodes")),
        "the delete's lookup scans no member table: {plan:?}"
    );
}

#[tokio::test]
async fn a_store_one_format_behind_gains_the_member_node_session_index_in_place() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    member_session(&store, "kept", 9).await;
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    assert!(
        !session_rows(&connection, "timeline_member_nodes", "kept").is_empty(),
        "the fixture owns member-tree rows"
    );
    let current = schema(&connection);
    let facts = rows(&connection, "timeline_events");
    let members = member_rows(&connection, "kept");
    as_previous_format(&connection);
    let previous = schema(&connection);
    let mut expected: Vec<String> = current
        .iter()
        .filter(|sql| {
            sql.as_str() != MEMBER_NODE_SESSION_INDEX
                && !sql.contains("workspace_grants")
                && !super::V76_ADDITIONS.contains(&sql.as_str())
        })
        .map(|sql| marker_text(sql, 63))
        .collect();
    expected.sort();
    assert_eq!(
        previous, expected,
        "the previous format's store is this one without the index"
    );
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(marker(&connection), [i64::from(STORE_FORMAT)]);
    assert!(
        indexed(&connection, "timeline_member_nodes_by_session"),
        "the upgrade creates the index"
    );
    assert_eq!(
        schema(&connection),
        current,
        "the upgrade restores the current format's schema"
    );
    assert_eq!(
        rows(&connection, "timeline_events"),
        facts,
        "the step rewrites no event"
    );
    assert_eq!(
        member_rows(&connection, "kept"),
        members,
        "the step rewrites no member row"
    );
}

#[tokio::test]
async fn deleting_a_session_removes_only_its_member_rows() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    member_session(&store, "kept", 7).await;
    member_session(&store, "victim", 5).await;
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    let kept = member_rows(&connection, "kept");
    let victim = member_rows(&connection, "victim");
    let kept_events = session_rows(&connection, "timeline_events", "kept");
    assert!(!victim[0].1.is_empty(), "the fixture owns member-tree rows");
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let root = rutis::Ctx::root().unwrap();
    let directory = database.0.parent().unwrap().canonicalize().unwrap();
    (&root.plugin(FileStoragePlugin::new(vec![directory])))
        .await
        .unwrap();
    let sessions = dim_app_server::storage::SessionStore::new(db.clone(), root.clone(), 0);
    assert!(sessions.delete_session("victim").await.unwrap());
    drop(sessions);
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(
        member_rows(&connection, "kept"),
        kept,
        "another Session's member rows are untouched"
    );
    for (table, rows) in member_rows(&connection, "victim") {
        assert!(rows.is_empty(), "the delete leaves no {table} row");
    }
    assert_eq!(
        session_rows(&connection, "timeline_events", "kept"),
        kept_events,
        "another Session's events are untouched"
    );
}

#[tokio::test]
async fn a_daemon_one_format_behind_reads_the_member_index_store_as_newer() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    member_session(&store, "kept", 3).await;
    store.close().await.unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    let current = schema(&connection);
    as_previous_format(&connection);
    let previous = schema(&connection);
    let expected: Vec<String> = previous
        .iter()
        .map(|sql| marker_text(sql, STORE_FORMAT))
        .collect();
    let mut indexed = expected.clone();
    indexed.push(MEMBER_NODE_SESSION_INDEX.to_owned());
    indexed.extend(super::V66_ADDITIONS.iter().map(|sql| (*sql).to_owned()));
    indexed.extend(super::V76_ADDITIONS.iter().map(|sql| (*sql).to_owned()));
    indexed.sort();
    assert_eq!(
        current, indexed,
        "v63 lacks the v64 index, v67 workspace grants and v76 plugin records"
    );
    drop(connection);

    let newer = Database::new();
    drop(SqliteStorage::open(newer.0.clone()).unwrap());
    Connection::open(&newer.0)
        .unwrap()
        .execute_batch(&format!(
            "CREATE INDEX counterfeit_by_session ON timeline_member_nodes(session_id);
             PRAGMA ignore_check_constraints=ON;
             UPDATE agent_store_format SET version={};",
            STORE_FORMAT + 1
        ))
        .unwrap();
    let Err(AgentError::Storage(message)) = SqliteStorage::open(newer.0.clone()) else {
        panic!("a newer store must be rejected");
    };
    assert!(message.contains("unsupported SQLite schema"), "{message}");
    let note = read_startup_note(&newer.0);
    assert!(
        note.contains(&format!("Store format: v{}", STORE_FORMAT + 1)),
        "{note}"
    );
    assert!(
        note.contains(&format!(
            "store-newer found={} supported={STORE_FORMAT}",
            STORE_FORMAT + 1
        )),
        "{note}"
    );
    assert!(
        note.contains(&format!("Run a build supporting v{}", STORE_FORMAT + 1)),
        "{note}"
    );
    assert!(
        !note.contains("is not a format this daemon recognizes"),
        "{note}"
    );

    let same = Database::new();
    drop(SqliteStorage::open(same.0.clone()).unwrap());
    Connection::open(&same.0)
        .unwrap()
        .execute_batch("CREATE INDEX counterfeit_by_session ON timeline_member_nodes(session_id)")
        .unwrap();
    assert!(SqliteStorage::open(same.0.clone()).is_err());
    let note = read_startup_note(&same.0);
    assert!(
        note.contains("is not a format this daemon recognizes"),
        "an unknown object beside the unchanged marker is unrecognized: {note}"
    );
    assert!(!note.contains("store-newer"), "{note}");
}
