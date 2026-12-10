use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};

const IMAGE: &[u8] = b"historical inline image bytes #1697";

fn content_hash(kind: &str, body: &str) -> String {
    format!(
        "{:x}",
        Sha256::new()
            .chain_update(kind)
            .chain_update([0])
            .chain_update(body)
            .finalize()
    )
}

fn insert_content(connection: &Connection, session: &str, kind: &str, body: &str) -> String {
    let hash = content_hash(kind, body);
    let sql = if is_v62_store(connection) {
        "INSERT INTO timeline_content (session_id, hash, kind, body) VALUES (?1, unhex(?2), ?3, ?4)"
    } else {
        "INSERT INTO timeline_content (session_id, hash, kind, body) VALUES (?1, ?2, ?3, ?4)"
    };
    connection
        .execute(sql, params![session, hash, kind, body])
        .unwrap();
    hash
}

fn insert_event(
    connection: &Connection,
    session: &str,
    sequence: u64,
    kind: &str,
    data: serde_json::Value,
) {
    let event_id = format!("event-{session}-{sequence}");
    let body = json!({
        "encoding": "event",
        "record": {
            "event": {
                "id": event_id,
                "sequence": sequence,
                "create_at": 1000 + sequence,
                "type": kind.split_once('/').unwrap().0,
                "name": kind.split_once('/').unwrap().1,
                "data": data,
            },
            "refs": null,
            "trace": null,
            "batch_end": sequence,
        }
    });
    if is_v62_store(connection) {
        connection
            .execute(
                "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, batch_end, kind, body, uuid_id, event_id, context_render, context_state) \
                 VALUES (?1, 'main', ?2, ?2, ?2, ?3, ?4, 0, ?5, 1, 0)",
                params![session, sequence as i64, kind, body.to_string(), event_id.as_bytes()],
            )
            .unwrap();
    } else {
        connection
            .execute(
                "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, kind, body, event_id, context_render, context_state) \
                 VALUES (?1, 'main', ?2, ?2, ?3, ?4, ?5, 1, 0)",
                params![session, sequence as i64, kind, body.to_string(), event_id],
            )
            .unwrap();
    }
}

fn content_rows(connection: &Connection, session: &str) -> Vec<String> {
    connection
        .prepare(
            "SELECT CASE WHEN typeof(hash)='blob' THEN lower(hex(hash)) ELSE hash END \
             || '|' || kind || '|' || body FROM timeline_content WHERE session_id=?1 \
             ORDER BY CASE WHEN typeof(hash)='blob' THEN lower(hex(hash)) ELSE hash END",
        )
        .unwrap()
        .query_map([session], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn reachable(connection: &Connection, session: &str) -> std::collections::BTreeSet<String> {
    let mut roots = std::collections::BTreeSet::new();
    let mut statement = connection
        .prepare("SELECT body FROM timeline_events WHERE session_id=?1")
        .unwrap();
    for body in statement
        .query_map([session], |row| row.get::<_, String>(0))
        .unwrap()
    {
        let body: serde_json::Value = serde_json::from_str(&body.unwrap()).unwrap();
        let mut stack = vec![&body];
        while let Some(value) = stack.pop() {
            match value {
                serde_json::Value::Object(object) => {
                    if let Some(refs) = object.get("refs").filter(|refs| !refs.is_null()) {
                        for key in ["list", "tools", "system"] {
                            if let Some(address) = refs.get(key).and_then(|value| value.as_str()) {
                                roots.insert(address.to_owned());
                            }
                        }
                        if let Some(messages) =
                            refs.get("messages").and_then(|value| value.as_array())
                        {
                            roots.extend(
                                messages
                                    .iter()
                                    .filter_map(|value| value.as_str())
                                    .map(str::to_owned),
                            );
                        }
                    }
                    stack.extend(object.values());
                }
                serde_json::Value::Array(values) => stack.extend(values),
                _ => {}
            }
        }
    }
    let mut closure = roots.clone();
    let mut pending: Vec<String> = roots.into_iter().collect();
    let v61 = is_v62_store(connection);
    let node_sql = if v61 {
        "SELECT body FROM timeline_content WHERE session_id=?1 AND hash=unhex(?2) AND kind='node'"
    } else {
        "SELECT body FROM timeline_content WHERE session_id=?1 AND hash=?2 AND kind='node'"
    };
    while let Some(address) = pending.pop() {
        let body: Option<String> = connection
            .query_row(node_sql, params![session, address], |row| row.get(0))
            .ok();
        let Some(body) = body else { continue };
        let Ok(body) = serde_json::from_str::<serde_json::Value>(&body) else {
            continue;
        };
        if let Some(parent) = body.get("parent").and_then(|value| value.as_str())
            && closure.insert(parent.to_owned())
        {
            pending.push(parent.to_owned());
        }
    }
    closure
}

async fn assert_every_fact_reads(database: &Database, session: &str) -> usize {
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let branches = store.branches(session).await.unwrap();
    let mut events = 0;
    for branch in &branches {
        let head = branch.sequence;
        if head == 0 {
            continue;
        }
        events += dim_agent_runtime::testing::store_events(
            store.as_ref(),
            &key(session, &branch.info.id),
            1..=head,
        )
        .await
        .unwrap_or_else(|failure| {
            panic!(
                "{} {session}: a fact names content the store lost: {failure}",
                branch.info.id
            )
        })
        .len();
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
    events
}

fn image_files(database: &Database) -> Vec<Vec<u8>> {
    let mut name = database.0.file_name().unwrap().to_os_string();
    name.push(".session-files");
    let directory = database.0.with_file_name(name);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files: Vec<Vec<u8>> = entries
        .filter_map(|entry| std::fs::read(entry.ok()?.path().join("image")).ok())
        .collect();
    files.sort();
    files
}

fn payload() -> String {
    STANDARD.encode(IMAGE)
}

fn v49_store_with_replaced_content(database: &Database) -> Connection {
    let connection = Connection::open(&database.0).unwrap();
    let mut statements = schema_of(49);
    statements.sort_by_key(|sql| {
        !sql.starts_with("CREATE TABLE ") && !sql.starts_with("CREATE VIRTUAL TABLE ")
    });
    for sql in statements {
        connection.execute_batch(&sql).unwrap();
    }
    connection
        .execute("INSERT INTO agent_store_format VALUES (49)", [])
        .unwrap();
    connection
        .execute(
            "INSERT INTO agents (agent_id, profile, is_default, owner_session_id) \
             VALUES ('agent', '{}', 1, NULL)",
            [],
        )
        .ok();
    for session in ["converted", "shared", "untouched"] {
        connection
            .execute(
                "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) \
                 VALUES (?1, ?2, 1, 'client')",
                params![
                    session,
                    serde_json::to_string(&SessionConfig::default()).unwrap()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO session_owners (session_id, agent_id, protocol_version) \
                 VALUES (?1, 'agent', 4)",
                [session],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO session_catalog (session_id, updated_at_ms, preview, cwd) \
                 VALUES (?1, 1, NULL, '/tmp')",
                [session],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO timeline_branches (session_id, branch_id, info, sequence) \
                 VALUES (?1, 'main', '{\"id\":\"main\"}', 0)",
                [session],
            )
            .unwrap();
    }
    let encoded = STANDARD.encode(IMAGE);
    let image = json!({
        "type": "image",
        "source": {"type": "base64", "mediaType": "image/png", "data": encoded}
    });

    let first = insert_content(
        &connection,
        "converted",
        "node",
        &json!({"parent": null, "message": {"role": "user", "content": [image.clone()]}})
            .to_string(),
    );
    let second = insert_content(
        &connection,
        "converted",
        "node",
        &json!({"parent": first, "message": {"role": "assistant", "content": "kept"}}).to_string(),
    );
    let tools = insert_content(
        &connection,
        "converted",
        "tools",
        &json!([{
            "name": "probe",
            "description": "d",
            "inputSchema": {"type": "object"},
            "source": "static"
        }])
        .to_string(),
    );
    let system = insert_content(&connection, "converted", "system", "\"sys\"");
    insert_content(
        &connection,
        "converted",
        "node",
        &json!({"parent": null, "message": {"role": "user", "content": "unreachable"}}).to_string(),
    );
    insert_event(
        &connection,
        "converted",
        1,
        "input/message",
        json!({"user": {"content": [image.clone()]}}),
    );
    insert_event(
        &connection,
        "converted",
        2,
        "model/call",
        json!({
            "turn_id": "turn", "request_id": "request",
            "request": {"providerId": "mock", "modelId": "test", "messages": []}
        }),
    );
    connection
        .execute(
            "UPDATE timeline_events SET body=json_set(body, '$.record.refs', json(?1)) \
             WHERE session_id='converted' AND sequence=2",
            [json!({"list": second, "length": 2, "tools": tools, "system": system}).to_string()],
        )
        .unwrap();

    insert_content(
        &connection,
        "shared",
        "node",
        &json!({"parent": null, "message": {"role": "user", "content": "shared stale"}})
            .to_string(),
    );
    insert_event(
        &connection,
        "shared",
        1,
        "input/message",
        json!({"user": {"content": [image]}}),
    );

    connection
        .execute(
            "INSERT INTO timeline_branches (session_id, branch_id, info, sequence) \
             VALUES ('converted', 'child', '{\"id\":\"child\",\"parent\":\"main\",\"branch_point\":2,\"create_anchor\":2}', 0)",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, kind, body, event_id, context_render, context_state) \
             SELECT session_id, 'child', sequence, last_sequence, kind, body, event_id, context_render, context_state \
             FROM timeline_events WHERE session_id='converted' AND branch_id='main'",
            [],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE timeline_branches SET sequence=2 WHERE session_id='converted' AND branch_id='child'",
            [],
        )
        .unwrap();
    let v16 = insert_content(
        &connection,
        "converted",
        "message",
        &json!({"role": "assistant", "content": "v16 message"}).to_string(),
    );
    insert_event(
        &connection,
        "converted",
        3,
        "model/call",
        json!({"turn_id": "turn", "request_id": "v16", "request": {"providerId": "mock", "modelId": "test", "messages": []}}),
    );
    connection
        .execute(
            "UPDATE timeline_events SET body=json_set(body, '$.record.refs', json(?1)) \
             WHERE session_id='converted' AND sequence=3",
            [json!({"messages": [v16], "tools": null, "system": null}).to_string()],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE timeline_branches SET sequence=3 WHERE session_id='converted' AND branch_id='main'",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO timeline_events (session_id, branch_id, sequence, last_sequence, kind, body, event_id, context_render, context_state) \
             SELECT session_id, 'child', sequence, last_sequence, kind, body, event_id, context_render, context_state \
             FROM timeline_events WHERE session_id='converted' AND branch_id='main' AND sequence=3",
            [],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE timeline_branches SET sequence=3 WHERE session_id='converted' AND branch_id='child'",
            [],
        )
        .unwrap();

    insert_content(
        &connection,
        "untouched",
        "node",
        &json!({"parent": null, "message": {"role": "user", "content": "plain"}}).to_string(),
    );
    insert_event(
        &connection,
        "untouched",
        1,
        "input/message",
        json!({"user": {"content": [{"type": "text", "text": "plain question"}]}}),
    );

    for session in ["converted", "shared", "untouched"] {
        let sequence: i64 = connection
            .query_row(
                "SELECT max(sequence) FROM timeline_events WHERE session_id=?1",
                [session],
                |row| row.get(0),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE timeline_branches SET sequence=?2 WHERE session_id=?1",
                params![session, sequence],
            )
            .unwrap();
    }
    connection
}

#[tokio::test]
async fn the_v50_conversion_removes_the_content_it_replaced() {
    let database = Database::new();
    drop(v49_store_with_replaced_content(&database));

    let (converted_before, untouched_before) = {
        let connection = Connection::open(&database.0).unwrap();
        (
            content_rows(&connection, "converted"),
            content_rows(&connection, "untouched"),
        )
    };
    let mut exported_before = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "converted", &mut exported_before)
        .await
        .unwrap();

    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 49);
    assert_eq!(migrated.to, STORE_FORMAT);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();

    assert_eq!(
        assert_every_fact_reads(&database, "converted").await,
        6,
        "both branches still rebuild every fact from its addresses"
    );
    assert_eq!(assert_every_fact_reads(&database, "shared").await, 1);

    let connection = Connection::open(&database.0).unwrap();
    let converted = content_rows(&connection, "converted");
    assert_eq!(
        content_rows(&connection, "untouched"),
        untouched_before,
        "the conversion rewrites no fact of a Session it never reached"
    );
    let image_row = converted_before
        .iter()
        .find(|row| row.contains(&payload()))
        .expect("the fixture holds one node with the inline image");
    let image = image_row.split('|').next().unwrap();
    let child_row = converted_before
        .iter()
        .find(|row| row.contains(&format!("\"parent\":\"{image}\"")))
        .expect("the fixture's next node names the image node");
    for replaced in [image_row, child_row] {
        assert!(
            !converted.contains(replaced),
            "the rewrite replaced {replaced} and the conversion kept it: \
             before={converted_before:?} after={converted:?}"
        );
    }
    assert!(
        converted.iter().all(|row| !row.contains(&payload())),
        "the base64 payload is gone: {converted:?}"
    );
    let unreached = converted_before
        .iter()
        .find(|row| row.contains("unreachable"))
        .expect("the fixture holds one unreachable node");
    assert!(
        converted.contains(unreached),
        "the conversion removes no row it did not replace: {converted:?}"
    );
    let reachable = reachable(&connection, "converted");
    for hash in &reachable {
        assert!(
            converted
                .iter()
                .any(|row| row.starts_with(&format!("{hash}|"))),
            "the request names {hash}, which the conversion removed"
        );
    }
    drop(connection);

    assert_eq!(
        image_files(&database),
        vec![IMAGE.to_vec()],
        "the shared image was written once and is still there"
    );

    let mut exported_after = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "converted", &mut exported_after)
        .await
        .unwrap();
    let before = String::from_utf8(exported_before).unwrap();
    let after = String::from_utf8(exported_after).unwrap();
    assert_eq!(
        before.lines().count(),
        after.lines().count(),
        "the reclaim adds and removes no exported line"
    );
    assert!(
        !after.contains(&payload()),
        "the export no longer carries the inline payload"
    );
    assert_eq!(
        after.matches("\"type\":\"file\"").count(),
        4,
        "every exported image source names its file: {after}"
    );
}

#[tokio::test]
async fn the_offline_entry_repairs_a_store_that_already_committed_v50() {
    let database = Database::new();
    drop(v49_store_with_replaced_content(&database));
    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 49);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let connection = Connection::open(&database.0).unwrap();
    dim_app_server::storage::initialize_session_member_index(&connection, "converted").unwrap();
    dim_app_server::storage::initialize_session_output_id_index(&connection, "converted").unwrap();
    drop(connection);
    let store = SqliteTimelineStore::new(db.clone());
    let call = |text: &str| {
        EventKind::ModelCall(ModelCallData {
            turn_id: "trace-turn".into(),
            request_id: "trace-request".into(),
            request: Arc::new(ModelRequest::new(
                "mock",
                "test",
                vec![Message::text(Role::User, text)],
            )),
            configuration: None,
            prompt: None,
            failure_chain: None,
        })
    };
    let mut traced = record(4, call("final request"));
    traced.trace = Some(TimelineTrace {
        event_id: traced.event.id.clone(),
        original: EventDraft::new(call("original request only in trace")),
        steps: vec![TraceStep {
            handler: "before".into(),
            result: Some(EventDraft::new(call("intermediate request only in trace"))),
        }],
    });
    append(&store, key("converted", "main"), vec![traced])
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let stale = json!({
        "parent": null,
        "message": {"role": "user", "content": [{
            "type": "image",
            "source": {"type": "base64", "mediaType": "image/png", "data": payload()}
        }]}
    })
    .to_string();
    let connection = Connection::open(&database.0).unwrap();
    for session in ["converted", "shared", "untouched"] {
        insert_content(&connection, session, "node", &stale);
    }
    let bytes_before: i64 = connection
        .query_row(
            "SELECT sum(length(CAST(body AS BLOB))) FROM timeline_content",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let before = content_rows(&connection, "converted");
    let mut exported_before = Vec::new();
    drop(connection);
    dim_app_server::storage::export_timeline(database.0.clone(), "converted", &mut exported_before)
        .await
        .unwrap();

    let vacuumed = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(vacuumed.reclaimed.rows, 6, "{vacuumed:?}");
    assert!(
        vacuumed.reclaimed.bytes >= (stale.len() as u64) * 3,
        "the removed payload covers the bodies it deleted: {}",
        vacuumed.reclaimed.bytes
    );
    assert!(vacuumed.before > 0, "the report states the size before");

    assert_eq!(
        assert_every_fact_reads(&database, "converted").await,
        7,
        "the repair removes no address a fact names"
    );
    let connection = Connection::open(&database.0).unwrap();
    let bytes_after: i64 = connection
        .query_row(
            "SELECT sum(length(CAST(body AS BLOB))) FROM timeline_content",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        vacuumed.reclaimed.bytes,
        u64::try_from(bytes_before - bytes_after).unwrap(),
        "removed bytes count only content bodies, not their hashes or kinds"
    );
    assert!(
        !content_rows(&connection, "converted")
            .iter()
            .any(|row| row.contains(&payload())),
        "the repaired store holds no base64 payload"
    );
    for row in &before {
        if row.contains(&payload()) || row.contains("unreachable") {
            continue;
        }
        assert!(
            content_rows(&connection, "converted").contains(row),
            "{row} was reachable and must stay"
        );
    }
    assert_eq!(
        marker(&connection),
        [i64::from(STORE_FORMAT)],
        "a repair writes no format marker"
    );
    drop(connection);

    let again = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(again.reclaimed.rows, 0, "a second run finds nothing");

    let mut exported_after = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "converted", &mut exported_after)
        .await
        .unwrap();
    assert_eq!(
        exported_before, exported_after,
        "the repair changes no fact another reader sees"
    );
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let config = store
        .session_config_text("converted")
        .await
        .unwrap()
        .unwrap();
    store
        .fork_session("converted", "fork", 4, &config)
        .await
        .unwrap();
    assert_eq!(
        dim_agent_runtime::testing::store_records(store.as_ref(), &key("converted", "main"), 1..=4)
            .await
            .unwrap()
            .iter()
            .map(|record| (
                record.event.clone(),
                serde_json::to_value(&record.trace).unwrap()
            ))
            .collect::<Vec<_>>(),
        dim_agent_runtime::testing::store_records(store.as_ref(), &key("fork", "main"), 1..=4)
            .await
            .unwrap()
            .iter()
            .map(|record| (
                record.event.clone(),
                serde_json::to_value(&record.trace).unwrap()
            ))
            .collect::<Vec<_>>(),
        "a fork after reclamation keeps requests and both trace drafts readable"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn a_repair_refuses_a_session_that_names_missing_content() {
    let database = Database::new();
    drop(v49_store_with_replaced_content(&database));
    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 49);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    let reachable = reachable(&connection, "converted");
    let live = reachable.iter().next().unwrap().clone();
    let before: Vec<String> = content_rows(&connection, "converted")
        .into_iter()
        .filter(|row| !row.starts_with(&format!("{live}|")))
        .collect();
    connection
        .execute(
            "DELETE FROM timeline_content WHERE session_id='converted' AND hash=unhex(?1)",
            [&live],
        )
        .unwrap();
    drop(connection);

    let error = match vacuum_store(database.0.clone()) {
        Ok(_) => panic!("a repair must refuse a Session that names missing content"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("does not hold"),
        "the repair names the damage: {error}"
    );
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(
        content_rows(&connection, "converted"),
        before,
        "a refused repair removes nothing"
    );
}

#[tokio::test]
async fn a_repair_removes_rows_and_no_external_file() {
    let database = Database::new();
    drop(v49_store_with_replaced_content(&database));
    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 49);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();
    let files = image_files(&database);
    assert_eq!(
        files,
        vec![IMAGE.to_vec()],
        "the conversion wrote the image"
    );

    let vacuumed = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(vacuumed.reclaimed.rows, 3, "{vacuumed:?}");
    assert_eq!(
        image_files(&database),
        files,
        "the maintenance entry removes no external file"
    );
    let connection = Connection::open(&database.0).unwrap();
    let owners: i64 = connection
        .query_row("SELECT count(*) FROM session_file_owners", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(owners, 2, "the shared image keeps an owner row per Session");
}

#[tokio::test]
async fn a_repair_refuses_the_whole_store_when_one_session_is_damaged() {
    let database = Database::new();
    drop(v49_store_with_replaced_content(&database));
    let migrated = dim_app_server::storage::migrate_store(database.0.clone()).unwrap();
    assert_eq!(migrated.from, 49);
    assert_eq!(migrated.to, STORE_FORMAT);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    db.close().await.unwrap();

    let tools = {
        let connection = Connection::open(&database.0).unwrap();
        insert_content(
            &connection,
            "shared",
            "node",
            &json!({"parent": null, "message": {"role": "user", "content": "kept"}}).to_string(),
        );
        let tools = insert_content(&connection, "shared", "tools", "[]");
        insert_event(
            &connection,
            "shared",
            3,
            "model/call",
            json!({"turn_id": "t", "request_id": "r",
                   "request": {"providerId": "m", "modelId": "m", "messages": []}}),
        );
        connection
            .execute(
                "UPDATE timeline_events SET body=json_set(body, '$.record.refs', json(?1)) \
                 WHERE session_id='shared' AND sequence=3",
                [json!({"messages": [], "tools": tools}).to_string()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE timeline_branches SET sequence=3 WHERE session_id='shared' AND branch_id='main'",
                [],
            )
            .unwrap();
        tools
    };
    let stale = json!({
        "parent": null,
        "message": {"role": "user", "content": [{
            "type": "image",
            "source": {"type": "base64", "mediaType": "image/png", "data": payload()}
        }]}
    })
    .to_string();
    let stored_before = {
        let connection = Connection::open(&database.0).unwrap();
        insert_content(&connection, "converted", "node", &stale);
        let rows: Vec<(String, Vec<String>)> = ["converted", "shared", "untouched"]
            .into_iter()
            .map(|session| (session.to_owned(), content_rows(&connection, session)))
            .collect();
        connection
            .execute(
                "DELETE FROM timeline_content WHERE session_id='shared' AND hash=unhex(?1)",
                [&tools],
            )
            .unwrap();
        rows
    };

    let interrupted = match vacuum_store(database.0.clone()) {
        Ok(_) => panic!("a store naming missing content must refuse the repair"),
        Err(error) => error,
    };
    assert!(
        interrupted.to_string().contains("does not hold"),
        "the repair names the damage: {interrupted}"
    );

    let connection = Connection::open(&database.0).unwrap();
    for (session, rows) in &stored_before {
        let expected: Vec<String> = rows
            .iter()
            .filter(|row| !row.starts_with(&tools))
            .cloned()
            .collect();
        assert_eq!(
            content_rows(&connection, session),
            expected,
            "a refused repair removes nothing from {session}"
        );
    }
    drop(connection);
    for session in ["converted", "untouched"] {
        assert_every_fact_reads(&database, session).await;
    }

    let connection = Connection::open(&database.0).unwrap();
    connection
        .execute("DELETE FROM timeline_content WHERE session_id='shared'", [])
        .unwrap();
    drop(connection);
    let missing_all = vacuum_store(database.0.clone()).unwrap_err();
    assert!(
        missing_all.to_string().contains("does not hold"),
        "a Session whose content rows are all missing must still be checked: {missing_all}"
    );
    let connection = Connection::open(&database.0).unwrap();
    for (session, rows) in &stored_before {
        let expected = if session == "shared" {
            &[][..]
        } else {
            rows.as_slice()
        };
        assert_eq!(
            content_rows(&connection, session),
            expected,
            "missing all content in one Session must prevent deletion in {session}"
        );
    }
    drop(connection);

    {
        let connection = Connection::open(&database.0).unwrap();
        let (_, rows) = stored_before
            .iter()
            .find(|(session, _)| session == "shared")
            .unwrap();
        for row in rows {
            let mut fields = row.splitn(3, '|');
            let hash = fields.next().unwrap();
            let kind = fields.next().unwrap();
            let body = fields.next().unwrap();
            connection
                .execute(
                    "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('shared',unhex(?1),?2,?3)",
                    params![hash, kind, body],
                )
                .unwrap();
        }
    }
    let finished = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(finished.reclaimed.rows, 5, "{finished:?}");
    let connection = Connection::open(&database.0).unwrap();
    for session in ["converted", "shared", "untouched"] {
        let reachable = reachable(&connection, session);
        let kept = content_rows(&connection, session);
        for row in &kept {
            assert!(
                reachable.contains(row.split('|').next().unwrap()),
                "{session} kept {row}, which nothing reaches"
            );
        }
    }
    drop(connection);
    assert_eq!(assert_every_fact_reads(&database, "untouched").await, 1);
    let again = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(again.reclaimed.rows, 0, "a finished repair selects nothing");
}
