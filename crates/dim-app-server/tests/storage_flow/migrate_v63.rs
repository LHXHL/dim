use super::content_compression::{call, prepare, request};
use super::*;
use dim_agent_runtime::testing::store_records;

#[tokio::test]
async fn daemon_migrate_upgrades_a_v62_store_in_place() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("migrate", &SessionConfig::default())
        .await
        .unwrap();
    let request = request(
        vec![
            Message::text(Role::User, "migrate me"),
            Message::text(Role::Assistant, "migrated"),
        ],
        false,
    );
    append(
        &store,
        key("migrate", "main"),
        vec![prepare(1, request.clone()), call(2, request)],
    )
    .await
    .unwrap();
    let expected = store_records(store.as_ref(), &key("migrate", "main"), 1..=2)
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let before = {
        let connection = Connection::open(&database.0).unwrap();
        content_encoding::without_content_encoding(&connection);
        connection
            .execute_batch(
                "PRAGMA foreign_keys=OFF;
                 DROP INDEX IF EXISTS timeline_member_nodes_by_session;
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
                 CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 62));
                 INSERT INTO agent_store_format VALUES (62);
                 PRAGMA foreign_keys=ON;",
            )
            .unwrap();
        connection
            .prepare(
                "SELECT lower(hex(hash)) || '|' || kind || '|' || quote(body) \
                 FROM timeline_content WHERE session_id='migrate' ORDER BY hash",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert!(!before.is_empty());

    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 62);
    assert_eq!(migrated.to, STORE_FORMAT);
    assert!(
        migrated.backup.is_none(),
        "a format step that only adds columns upgrades in place without a backup; a step that rewrites stored rows takes the offline staged migration with a backup"
    );
    let connection = Connection::open(&database.0).unwrap();
    let after: Vec<String> = connection
        .prepare(
            "SELECT lower(hex(hash)) || '|' || kind || '|' || quote(body) \
             FROM timeline_content WHERE session_id='migrate' ORDER BY hash",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        after, before,
        "the in-place migration must not rewrite a row"
    );
    assert_eq!(schema(&connection), schema_of(STORE_FORMAT));
    assert_eq!(
        connection
            .query_row("SELECT version FROM agent_store_format", [], |row| row
                .get::<_, u32>(0))
            .unwrap(),
        STORE_FORMAT
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE encoding != 0 OR refs IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let reread = store_records(store.as_ref(), &key("migrate", "main"), 1..=2)
        .await
        .unwrap();
    assert_eq!(reread.len(), expected.len());
    for (actual, expected) in reread.iter().zip(&expected) {
        assert_eq!(actual.event, expected.event);
        assert_eq!(
            serde_json::to_value(&actual.trace).unwrap(),
            serde_json::to_value(&expected.trace).unwrap()
        );
    }
    store.close().await.unwrap();
    db.close().await.unwrap();

    let again = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(again.from, STORE_FORMAT);
    assert_eq!(again.to, STORE_FORMAT);
    assert!(again.backup.is_none());
}
