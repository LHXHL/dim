use super::*;
use dim_agent_runtime::testing::store_records;
use dim_agent_runtime::{
    QueryComparison, QueryFilter, QueryOperand, QueryPage, QuerySelect, QuerySpec,
    TimelineReadScope, TimelineReadSegment,
};
use serde_json::{Value, json};
use std::num::NonZeroU64;

fn tool(name: &str, description: String) -> ToolDefinition {
    serde_json::from_value(json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object"},
        "source": "static"
    }))
    .unwrap()
}

fn system(prompt: String) -> Arc<SystemPrompt> {
    Arc::new(SystemPrompt::Text(prompt))
}

fn snapshot() -> ModelCapabilitySnapshot {
    let mut capabilities = ModelCapabilities::with_limits(128_000, 16_384);
    capabilities.provider_state = Some(
        json!({"padding": "p".repeat(3000)})
            .as_object()
            .unwrap()
            .clone(),
    );
    ModelCapabilitySnapshot {
        target: ModelId {
            provider_id: "mock".into(),
            model_id: "test".into(),
        },
        capabilities,
        reasoning: None,
        service_tier: None,
    }
}

fn response_output(payload: &str, needle: &str) -> ProviderResponseOutput {
    ProviderResponseOutput {
        model_id: "test".into(),
        endpoint: "mock/endpoint".into(),
        items: vec![
            json!({"type":"message","signature":"sig","payload":format!("{payload}{needle}")})
                .as_object()
                .unwrap()
                .clone(),
        ],
    }
}

pub(super) fn request(messages: Vec<Message>, large: bool) -> Arc<ModelRequest> {
    let mut request = ModelRequest::new("mock", "test", messages);
    if large {
        request.tools = Some(Arc::new(vec![tool("probe", "t".repeat(3000))]));
        request.system = Some(system("s".repeat(3000)));
        request.capability_snapshot = Some(snapshot());
    }
    Arc::new(request)
}

pub(super) fn prepare(sequence: u64, request: Arc<ModelRequest>) -> StoredEvent {
    record(
        sequence,
        EventKind::ContextPrepare(ContextPrepareData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            through: 0,
            request,
            configuration: None,
            prompt: None,
            recovery: None,
            failure_chain: None,
        }),
    )
}

pub(super) fn call(sequence: u64, request: Arc<ModelRequest>) -> StoredEvent {
    record(
        sequence,
        EventKind::ModelCall(ModelCallData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            request,
            configuration: None,
            prompt: None,
            failure_chain: None,
        }),
    )
}

fn read_scope(session: &str, through: u64) -> TimelineReadScope {
    TimelineReadScope {
        key: key(session, "main"),
        through,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through,
            stored_through: through,
            tail: vec![],
        }],
    }
}

async fn assert_query_parity(
    sqlite: &SqliteTimelineStore,
    memory: &MemoryTimelineStore,
    scope: &TimelineReadScope,
    spec: &QuerySpec,
) {
    let page = QueryPage {
        limit: NonZeroU64::new(32).unwrap(),
        after: None,
    };
    let actual = sqlite.query(scope, spec, Some(&page)).await.unwrap();
    let expected = memory.query(scope, spec, Some(&page)).await.unwrap();
    assert_eq!(
        serde_json::to_value(&actual.result).unwrap(),
        serde_json::to_value(&expected.result).unwrap(),
        "query mismatch: {spec:?}"
    );
}

async fn publish_memory(memory: &MemoryTimelineStore, key: TimelineKey, records: Vec<StoredEvent>) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    memory
        .append(
            key,
            records,
            Box::new(move |result| {
                let _ = sender.send(result);
            }),
        )
        .unwrap();
    receiver.await.unwrap().unwrap();
}

fn node_body_len(text: &str) -> usize {
    serde_json::to_string(&json!({
        "parent": Value::Null,
        "message": Message::text(Role::User, text),
    }))
    .unwrap()
    .len()
}

fn content_row(connection: &Connection, session: &str, kind: &str) -> (i64, String, i64) {
    connection
        .query_row(
            "SELECT encoding, typeof(body), length(CAST(body AS BLOB)) FROM timeline_content \
             WHERE session_id=?1 AND kind=?2 AND encoding=1 ORDER BY length(CAST(body AS BLOB)) DESC LIMIT 1",
            params![session, kind],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn large_content_rows_compress_by_kind_and_read_back_like_memory() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let memory = MemoryTimelineStore::default();
    for backend in [&*store as &dyn TimelineStore, &memory] {
        backend
            .create_session("compress", &SessionConfig::default())
            .await
            .unwrap();
    }

    let large_messages = vec![
        Message::text(Role::User, "small request message"),
        Message::text(Role::User, format!("x{}needle", "x".repeat(3000))),
        Message::text(Role::Assistant, "answer"),
    ];
    let large = request(large_messages.clone(), true);
    let mut prepare_record = prepare(2, large.clone());
    let draft_messages = vec![Message::text(
        Role::User,
        format!("draft {}", "d".repeat(3000)),
    )];
    prepare_record.trace = Some(TimelineTrace {
        event_id: prepare_record.event.id.clone(),
        original: EventDraft::new(prepare_record.event.kind.clone()),
        steps: vec![TraceStep {
            handler: "before".into(),
            result: Some(EventDraft::new(EventKind::ContextPrepare(
                ContextPrepareData {
                    turn_id: "turn".into(),
                    request_id: "request".into(),
                    through: 0,
                    request: request(draft_messages, true),
                    configuration: None,
                    prompt: None,
                    recovery: None,
                    failure_chain: None,
                },
            ))),
        }],
    });

    let changes: Vec<Value> = (0..3)
        .map(|index| json!({"index": index, "blob": format!("{}{index}", "z".repeat(2000))}))
        .collect();
    let records = vec![
        record(
            1,
            EventKind::InputMessage(InputMessageData {
                web_search: Some(true),
                ..InputMessageData::text("go", None)
            }),
        ),
        prepare_record,
        call(3, large.clone()),
        record(
            4,
            EventKind::ModelContent(ModelContentData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                content: vec![MessagePart::Text {
                    text: "done".into(),
                    start_time: None,
                    end_time: None,
                    provider_metadata: None,
                }],
                response_output: Some(response_output(&"o".repeat(3000), "needle")),
            }),
        ),
        record(
            5,
            EventKind::ProviderTool(ProviderToolData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call: ProviderToolOutput {
                    call_id: "call".into(),
                    name: "search".into(),
                    input: json!({"q": "needle"}).as_object().unwrap().clone(),
                    output: json!({"matches": "m".repeat(3000)})
                        .as_object()
                        .unwrap()
                        .clone(),
                    is_error: false,
                },
            }),
        ),
        record(
            6,
            EventKind::Source(SourceData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                source: SourceReference {
                    id: "source".into(),
                    url: format!("https://example.invalid/{}", "u".repeat(2000)),
                    title: Some("needle source".into()),
                    provider_metadata: None,
                },
            }),
        ),
        record(
            7,
            EventKind::Extension(
                ExtensionEvent::new("rows", "array", json!({"changes": changes})).unwrap(),
            ),
        ),
    ];

    append(&store, key("compress", "main"), records.clone())
        .await
        .unwrap();
    publish_memory(&memory, key("compress", "main"), records.clone()).await;
    store.close().await.unwrap();
    db.close().await.unwrap();

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let main = key("compress", "main");
    let sqlite = store_records(store.as_ref(), &main, 1..=7).await.unwrap();
    let expected = store_records(&memory, &main, 1..=7).await.unwrap();
    assert_eq!(sqlite.len(), records.len());
    for (actual, expected) in sqlite.iter().zip(&expected) {
        assert_eq!(actual.event, expected.event);
        assert_eq!(
            serde_json::to_value(&actual.trace).unwrap(),
            serde_json::to_value(&expected.trace).unwrap()
        );
    }
    assert_eq!(
        serde_json::to_value(store.trace(&main, 2).await.unwrap()).unwrap(),
        serde_json::to_value(&records[1].trace).unwrap()
    );

    let scope = read_scope("compress", 7);
    for spec in [
        QuerySpec {
            filter: Some(QueryFilter::Present {
                value: QueryOperand::Field {
                    path: "data.response_output".into(),
                },
            }),
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into(), "data.response_output".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(QueryFilter::And {
                conditions: vec![
                    QueryFilter::Compare {
                        left: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        comparison: QueryComparison::Eq,
                        right: QueryOperand::Value {
                            value: json!("step/model-content"),
                        },
                    },
                    QueryFilter::TextCandidate {
                        field: "data".into(),
                        partition_by: vec![],
                        terms: vec!["needle".into()],
                    },
                ],
            }),
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
    ] {
        assert_query_parity(&store, &memory, &scope, &spec).await;
    }

    let connection = Connection::open(&database.0).unwrap();
    for kind in [
        "node",
        "tools",
        "system",
        "capability-snapshot",
        "response-output",
        "array-element",
    ] {
        let (encoding, typeof_body, bytes) = content_row(&connection, "compress", kind);
        assert_eq!(encoding, 1, "{kind} must be stored compressed");
        assert_eq!(typeof_body, "blob", "{kind} body must be a BLOB");
        assert!(
            bytes < 1024,
            "{kind} stores {bytes} bytes, not its 3 KB body"
        );
    }
    let small: Vec<(i64, String)> = connection
        .prepare(
            "SELECT encoding, typeof(body) FROM timeline_content \
             WHERE session_id='compress' AND kind='node' AND encoding=0 AND length(CAST(body AS BLOB)) < 200",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(!small.is_empty(), "the small node rows exist");
    assert!(
        small
            .iter()
            .all(|(encoding, kind)| *encoding == 0 && kind == "text"),
        "small rows stay text: {small:?}"
    );
    drop(connection);
    store.close().await.unwrap();
    db.close().await.unwrap();

    let pad = 1024 - node_body_len("");
    assert_eq!(node_body_len(&"a".repeat(pad)), 1024);
    assert_eq!(node_body_len(&"a".repeat(pad + 1)), 1025);
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    for (session, text) in [
        ("edge-small", "a".repeat(pad)),
        ("edge-large", "a".repeat(pad + 1)),
    ] {
        store
            .create_session(session, &SessionConfig::default())
            .await
            .unwrap();
        append(
            &store,
            key(session, "main"),
            vec![prepare(
                1,
                request(vec![Message::text(Role::User, text)], false),
            )],
        )
        .await
        .unwrap();
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    let edge = |session: &str| -> (i64, String, i64) {
        connection
            .query_row(
                "SELECT encoding, typeof(body), length(CAST(body AS BLOB)) FROM timeline_content \
                 WHERE session_id=?1 ORDER BY hash LIMIT 1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    assert_eq!(edge("edge-small"), (0, "text".into(), 1024));
    assert_eq!(edge("edge-large").0, 1);
    assert_eq!(edge("edge-large").1, "blob");
    drop(connection);
}

#[tokio::test]
async fn text_rows_carry_their_references_only_in_their_bodies() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("text-refs", &SessionConfig::default())
        .await
        .unwrap();
    let request = request(
        vec![
            Message::text(Role::User, "small"),
            Message::text(Role::User, format!("large {}", "q".repeat(3000))),
        ],
        false,
    );
    append(&store, key("text-refs", "main"), vec![prepare(1, request)])
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    let text_with_refs: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_content \
             WHERE session_id='text-refs' AND encoding=0 AND refs IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        text_with_refs, 0,
        "a text row keeps its references only in its body"
    );
    let compressed_with_refs: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_content \
             WHERE session_id='text-refs' AND encoding=1 AND refs IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        compressed_with_refs > 0,
        "a compressed row records its references"
    );
}

#[tokio::test]
async fn a_v62_store_upgrades_in_place_and_keeps_mixed_rows_reachable() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("mixed", &SessionConfig::default())
        .await
        .unwrap();
    let mut old_answer = Message::text(Role::Assistant, "first answer");
    old_answer.response_output = Some(response_output(&"r".repeat(3000), "legacy-output"));
    let old_request = request(
        vec![
            Message::text(Role::User, "first message"),
            old_answer.clone(),
        ],
        false,
    );
    append(
        &store,
        key("mixed", "main"),
        vec![
            record(
                1,
                EventKind::InputMessage(InputMessageData::text("start", None)),
            ),
            prepare(2, old_request.clone()),
            call(3, old_request.clone()),
        ],
    )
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
                 FROM timeline_content WHERE session_id='mixed' ORDER BY hash",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert!(!before.is_empty());

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let connection = Connection::open(&database.0).unwrap();
    let after: Vec<String> = connection
        .prepare(
            "SELECT lower(hex(hash)) || '|' || kind || '|' || quote(body) \
             FROM timeline_content WHERE session_id='mixed' ORDER BY hash",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        after, before,
        "the format step must not rewrite content rows"
    );
    assert_eq!(
        connection
            .query_row("SELECT version FROM agent_store_format", [], |row| row
                .get::<_, u32>(0),)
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
        0,
        "every row of a v62 store is an old row after the upgrade"
    );
    let old_nodes: Vec<String> = connection
        .prepare(
            "SELECT lower(hex(hash)) FROM timeline_content \
             WHERE session_id='mixed' AND kind='node' ORDER BY hash",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(old_nodes.len(), 2);
    drop(connection);

    let mut crossed = Message::text(
        Role::User,
        format!("cross the upgrade {}", "n".repeat(3000)),
    );
    crossed.response_output = Some(response_output(&"n".repeat(3000), "new-output"));
    let mixed_request = request(
        vec![
            Message::text(Role::User, "first message"),
            old_answer.clone(),
            crossed,
        ],
        false,
    );
    append(
        &store,
        key("mixed", "main"),
        vec![prepare(4, mixed_request.clone()), call(5, mixed_request)],
    )
    .await
    .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&database.0).unwrap();
    let (encoding, refs): (i64, Option<String>) = connection
        .query_row(
            "SELECT encoding, refs FROM timeline_content \
             WHERE session_id='mixed' AND kind='node' AND encoding=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(encoding, 1, "the node written after the upgrade compresses");
    let refs: Value = serde_json::from_str(refs.as_deref().unwrap()).unwrap();
    assert!(
        old_nodes.contains(&refs["parent"].as_str().unwrap().to_owned()),
        "the new node parents onto an old row: {refs}"
    );
    let reachable: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_content WHERE session_id='mixed' AND kind='node'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reachable, 3);
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let expected = store_records(store.as_ref(), &key("mixed", "main"), 1..=5)
        .await
        .unwrap();
    for through in 1..=5 {
        let events = dim_agent_runtime::testing::store_events(
            store.as_ref(),
            &key("mixed", "main"),
            1..=through,
        )
        .await
        .unwrap();
        assert_eq!(
            events,
            expected[..through as usize]
                .iter()
                .map(|record| record.event.clone())
                .collect::<Vec<_>>(),
            "through {through}"
        );
    }
    for range in [1..=2, 2..=4, 3..=5] {
        let records = store_records(store.as_ref(), &key("mixed", "main"), range.clone())
            .await
            .unwrap();
        for record in records {
            let sequence = record.event.sequence as usize;
            assert_eq!(record.event, expected[sequence - 1].event);
        }
    }

    store.close().await.unwrap();
    db.close().await.unwrap();
    let vacuumed = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(
        vacuumed.reclaimed.rows, 0,
        "no reachable content row may be reclaimed across the mixed chain"
    );
    let connection = Connection::open(&database.0).unwrap();
    for hash in &old_nodes {
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE session_id='mixed' AND hash=unhex(?1)",
                [hash],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(present, 1, "old node {hash} survives the vacuum");
    }
    let config = connection
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id='mixed'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .fork_session("mixed", "fork", 5, &config)
        .await
        .unwrap();
    let fork = key("fork", "main");
    let forked = store_records(store.as_ref(), &fork, 1..=5).await.unwrap();
    for record in &forked {
        let sequence = record.event.sequence as usize;
        assert_eq!(record.event, expected[sequence - 1].event);
    }
    store.rollback_session("mixed").await.unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();
    vacuum_store(database.0.clone()).unwrap();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let reread = store_records(store.as_ref(), &fork, 1..=5).await.unwrap();
    assert_eq!(reread.len(), 5);
    for record in &reread {
        let sequence = record.event.sequence as usize;
        assert_eq!(record.event, expected[sequence - 1].event);
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn compressed_rows_export_back_up_restore_and_refuse_a_newer_store() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("export", &SessionConfig::default())
        .await
        .unwrap();
    let request = request(
        vec![
            Message::text(Role::User, format!("export {}", "e".repeat(3000))),
            Message::text(Role::Assistant, "answer"),
        ],
        true,
    );
    append(
        &store,
        key("export", "main"),
        vec![
            prepare(1, request.clone()),
            record(
                2,
                EventKind::ModelContent(ModelContentData {
                    turn_id: "turn".into(),
                    request_id: "request".into(),
                    content: vec![MessagePart::Text {
                        text: "done".into(),
                        start_time: None,
                        end_time: None,
                        provider_metadata: None,
                    }],
                    response_output: Some(response_output(&"r".repeat(3000), "export-needle")),
                }),
            ),
        ],
    )
    .await
    .unwrap();
    let expected = store_records(store.as_ref(), &key("export", "main"), 1..=2)
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let compressed: i64 = Connection::open(&database.0)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM timeline_content WHERE session_id='export' AND encoding=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(compressed > 0, "the exported rows are stored compressed");

    let mut exported = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "export", &mut exported)
        .await
        .unwrap();
    let exported = String::from_utf8(exported).unwrap();
    assert!(exported.contains("export-needle"));
    assert!(exported.contains(&"e".repeat(3000)));

    let archive = database.0.parent().unwrap().join("archive");
    dim_app_server::storage::backup_store(database.0.clone(), archive.clone()).unwrap();
    let holder = Database::new();
    let restored = holder.0.parent().unwrap().join("store");
    dim_app_server::storage::restore_store(archive, restored.clone()).unwrap();
    let db = SqliteStorage::open(restored.join("dimcode.sqlite")).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let reread = store_records(store.as_ref(), &key("export", "main"), 1..=2)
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

    let newer = Database::new();
    std::fs::copy(&database.0, &newer.0).unwrap();
    let future = STORE_FORMAT + 1;
    Connection::open(&newer.0)
        .unwrap()
        .execute_batch(&format!(
            "DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
             INSERT INTO agent_store_format VALUES ({future});"
        ))
        .unwrap();
    assert!(matches!(
        SqliteStorage::open(newer.0.clone()),
        Err(AgentError::Storage(_))
    ));
    let note = read_startup_note(&newer.0);
    assert!(
        note.contains(&format!(
            "store-newer found={future} supported={STORE_FORMAT}"
        )),
        "{note}"
    );
}

#[tokio::test]
async fn damaged_compressed_rows_are_refused_and_nothing_is_reclaimed() {
    let base = Database::new();
    let db = SqliteStorage::open(base.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("damaged", &SessionConfig::default())
        .await
        .unwrap();
    let request = request(
        vec![Message::text(
            Role::User,
            format!("damage {}", "q".repeat(3000)),
        )],
        false,
    );
    append(&store, key("damaged", "main"), vec![prepare(1, request)])
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&base.0).unwrap();
    let (hash, body, count): (String, Vec<u8>, i64) = connection
        .query_row(
            "SELECT lower(hex(hash)), body, (SELECT count(*) FROM timeline_content WHERE session_id='damaged') \
             FROM timeline_content WHERE session_id='damaged' AND kind='node' AND encoding=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(count > 0);
    drop(connection);

    let mut cases: Vec<(&str, String)> = Vec::new();
    let mut flipped = body.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 0xff;
    cases.push((
        "tampered BLOB",
        format!(
            "UPDATE timeline_content SET body=x'{}' WHERE session_id='damaged' AND hash=unhex('{hash}')",
            flipped
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
    ));
    let truncated = &body[..body.len() / 2];
    cases.push((
        "truncated frame",
        format!(
            "UPDATE timeline_content SET body=x'{}' WHERE session_id='damaged' AND hash=unhex('{hash}')",
            truncated
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
    ));
    cases.push((
        "unknown encoding",
        format!(
            "UPDATE timeline_content SET encoding=7 WHERE session_id='damaged' AND hash=unhex('{hash}')"
        ),
    ));
    let replacement = r#"{"parent":null,"message":{"role":"user","content":"not the stored row"}}"#;
    cases.push((
        "hash mismatch",
        format!(
            "UPDATE timeline_content SET body='{replacement}', encoding=0 WHERE session_id='damaged' AND hash=unhex('{hash}')"
        ),
    ));
    cases.push((
        "missing row",
        format!("DELETE FROM timeline_content WHERE session_id='damaged' AND hash=unhex('{hash}')"),
    ));

    for (name, sql) in cases {
        let damaged = Database::new();
        std::fs::copy(&base.0, &damaged.0).unwrap();
        Connection::open(&damaged.0)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();

        let db = SqliteStorage::open(damaged.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            matches!(
                dim_agent_runtime::testing::store_events(
                    store.as_ref(),
                    &key("damaged", "main"),
                    1..=1
                )
                .await,
                Err(AgentError::Storage(_))
            ),
            "{name}: a point read must refuse the damaged row"
        );

        let mut exported = Vec::new();
        assert!(
            matches!(
                dim_app_server::storage::export_timeline(
                    damaged.0.clone(),
                    "damaged",
                    &mut exported
                )
                .await,
                Err(AgentError::Storage(_))
            ),
            "{name}: export must refuse the damaged row"
        );

        let rows_before: i64 = Connection::open(&damaged.0)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE session_id='damaged'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            matches!(vacuum_store(damaged.0.clone()), Err(AgentError::Storage(_))),
            "{name}: vacuum must refuse to plan around a damaged row"
        );
        let rows_after: i64 = Connection::open(&damaged.0)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE session_id='damaged'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows_before, rows_after, "{name}: vacuum deletes nothing");
        store.close().await.unwrap();
        db.close().await.unwrap();
    }
}

#[tokio::test]
async fn compressed_node_rows_must_record_the_references_their_bodies_carry() {
    let base = Database::new();
    let db = SqliteStorage::open(base.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("refs", &SessionConfig::default())
        .await
        .unwrap();
    let request = request(
        vec![Message::text(
            Role::User,
            format!("refs {}", "q".repeat(3000)),
        )],
        false,
    );
    append(&store, key("refs", "main"), vec![prepare(1, request)])
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    let connection = Connection::open(&base.0).unwrap();
    let hash: String = connection
        .query_row(
            "SELECT lower(hex(hash)) FROM timeline_content \
             WHERE session_id='refs' AND kind='node' AND encoding=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(connection);

    let cases = [
        (
            "missing references",
            format!(
                "UPDATE timeline_content SET refs=NULL WHERE session_id='refs' AND hash=unhex('{hash}')"
            ),
        ),
        (
            "stale references",
            format!(
                "UPDATE timeline_content SET refs=json_set(refs,'$.parent',lower(hex(hash))) WHERE session_id='refs' AND hash=unhex('{hash}')"
            ),
        ),
    ];
    for (name, sql) in cases {
        let damaged = Database::new();
        std::fs::copy(&base.0, &damaged.0).unwrap();
        Connection::open(&damaged.0)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
        let rows_before: i64 = Connection::open(&damaged.0)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE session_id='refs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            matches!(vacuum_store(damaged.0.clone()), Err(AgentError::Storage(_))),
            "{name}: a compressed node must keep the references its body carries"
        );
        let rows_after: i64 = Connection::open(&damaged.0)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM timeline_content WHERE session_id='refs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows_before, rows_after, "{name}: vacuum deletes nothing");
    }
}

#[tokio::test]
async fn content_past_the_decoded_limit_stays_text_and_reads_back() {
    const LIMIT: usize = 16 << 20;
    let pad = LIMIT - node_body_len("");
    assert_eq!(node_body_len(&"a".repeat(pad)), LIMIT);
    assert_eq!(node_body_len(&"a".repeat(pad + 1)), LIMIT + 1);
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    for (session, size, encoding) in [("at-limit", pad, 1), ("past-limit", pad + 1, 0)] {
        store
            .create_session(session, &SessionConfig::default())
            .await
            .unwrap();
        let record = prepare(
            1,
            request(vec![Message::text(Role::User, "a".repeat(size))], false),
        );
        append(&store, key(session, "main"), vec![record.clone()])
            .await
            .unwrap();
        let reread = store_records(store.as_ref(), &key(session, "main"), 1..=1)
            .await
            .unwrap();
        assert_eq!(reread.len(), 1);
        assert_eq!(reread[0].event, record.event);
        let (stored, typeof_body, bytes): (i64, String, i64) = {
            let connection = Connection::open(&database.0).unwrap();
            connection
                .query_row(
                    "SELECT encoding, typeof(body), length(CAST(body AS BLOB)) \
                     FROM timeline_content WHERE session_id=?1 AND kind='node'",
                    [session],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap()
        };
        assert_eq!(stored, encoding, "{session}: encoding");
        assert_eq!(typeof_body, if encoding == 1 { "blob" } else { "text" });
        if encoding == 1 {
            assert!(bytes < LIMIT as i64, "{session}: compressed size {bytes}");
        } else {
            assert_eq!(bytes, (LIMIT + 1) as i64, "{session}: stored text size");
        }
    }
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn new_content_frames_record_their_content_size() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("sized-frame", &SessionConfig::default())
        .await
        .unwrap();
    append(
        &store,
        key("sized-frame", "main"),
        vec![prepare(
            1,
            request(vec![Message::text(Role::User, "s".repeat(3000))], false),
        )],
    )
    .await
    .unwrap();

    let connection = Connection::open(&database.0).unwrap();
    let (stored, encoding): (Vec<u8>, i64) = connection
        .query_row(
            "SELECT body, encoding FROM timeline_content \
             WHERE session_id='sized-frame' AND kind='node'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    drop(connection);
    assert_eq!(encoding, 1);
    let plain = zstd::stream::decode_all(stored.as_slice()).unwrap();
    assert!(plain.len() > 1024);
    assert_eq!(
        zstd::zstd_safe::get_frame_content_size(&stored).unwrap(),
        Some(plain.len() as u64)
    );

    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn content_frames_without_a_declared_size_read_through_the_fallback() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("streamed-frame", &SessionConfig::default())
        .await
        .unwrap();
    let record = prepare(
        1,
        request(vec![Message::text(Role::User, "f".repeat(3000))], false),
    );
    append(&store, key("streamed-frame", "main"), vec![record.clone()])
        .await
        .unwrap();

    let streamed = {
        let connection = Connection::open(&database.0).unwrap();
        let (stored, encoding): (Vec<u8>, i64) = connection
            .query_row(
                "SELECT body, encoding FROM timeline_content \
                 WHERE session_id='streamed-frame' AND kind='node'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(encoding, 1);
        let plain = zstd::stream::decode_all(stored.as_slice()).unwrap();
        let streamed = zstd::stream::encode_all(plain.as_slice(), 3).unwrap();
        connection
            .execute(
                "UPDATE timeline_content SET body=?1 \
                 WHERE session_id='streamed-frame' AND kind='node'",
                params![streamed],
            )
            .unwrap();
        streamed
    };
    assert_eq!(
        zstd::zstd_safe::get_frame_content_size(&streamed).unwrap(),
        None
    );

    let reread = store_records(store.as_ref(), &key("streamed-frame", "main"), 1..=1)
        .await
        .unwrap();
    assert_eq!(reread.len(), 1);
    assert_eq!(reread[0].event, record.event);

    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn a_frame_declaring_more_than_the_decoded_limit_is_not_trusted() {
    const LIMIT: usize = 16 << 20;
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("past-size", &SessionConfig::default())
        .await
        .unwrap();
    let pad = LIMIT - node_body_len("");
    append(
        &store,
        key("past-size", "main"),
        vec![prepare(
            1,
            request(vec![Message::text(Role::User, "a".repeat(pad + 1))], false),
        )],
    )
    .await
    .unwrap();

    let compressed = {
        let connection = Connection::open(&database.0).unwrap();
        let (plain, encoding): (String, i64) = connection
            .query_row(
                "SELECT body, encoding FROM timeline_content \
                 WHERE session_id='past-size' AND kind='node'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(encoding, 0);
        assert_eq!(plain.len(), LIMIT + 1);
        let compressed = zstd::bulk::compress(plain.as_bytes(), 3).unwrap();
        connection
            .execute(
                "UPDATE timeline_content SET body=?1, encoding=1 \
                 WHERE session_id='past-size' AND kind='node'",
                params![compressed],
            )
            .unwrap();
        compressed
    };
    assert_eq!(
        zstd::zstd_safe::get_frame_content_size(&compressed).unwrap(),
        Some((LIMIT + 1) as u64)
    );

    assert!(matches!(
        store_records(store.as_ref(), &key("past-size", "main"), 1..=1).await,
        Err(AgentError::Storage(message)) if message.contains("content body decodes past")
    ));

    store.close().await.unwrap();
    db.close().await.unwrap();
}
