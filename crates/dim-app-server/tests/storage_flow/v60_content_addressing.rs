use super::*;
use dim_agent_capabilities::history::{context_messages, project_context_history, summary_message};
use dim_agent_runtime::testing::store_records;
use dim_agent_runtime::{
    QueryComparison, QueryFilter, QueryOperand, QueryOutput, QueryPage, QuerySelect, QuerySpec,
    TimelineReadScope, TimelineReadSegment,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::num::NonZeroU64;

fn capability_snapshot(model_id: &str) -> ModelCapabilitySnapshot {
    ModelCapabilitySnapshot {
        target: ModelId {
            provider_id: "deepseek".into(),
            model_id: model_id.into(),
        },
        capabilities: ModelCapabilities {
            vision: true,
            ..ModelCapabilities::with_limits(128_000, 16_384)
        },
        reasoning: None,
        service_tier: None,
    }
}

fn response_output(model_id: &str, padding_len: usize, token: &str) -> ProviderResponseOutput {
    let mut item = serde_json::Map::new();
    item.insert("type".into(), json!("message"));
    item.insert("signature".into(), json!(format!("sig-中文-{token}")));
    item.insert("payload".into(), json!("x".repeat(padding_len)));
    ProviderResponseOutput {
        model_id: model_id.into(),
        endpoint: DEEPSEEK_RESPONSES_ENDPOINT.into(),
        items: vec![item],
    }
}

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

fn sample_request(
    model_id: &str,
    snapshot: Option<ModelCapabilitySnapshot>,
    messages: Vec<Message>,
) -> Arc<ModelRequest> {
    let mut request = ModelRequest::new("deepseek", model_id, messages);
    request.capability_snapshot = snapshot;
    request.tools = Some(Arc::new(vec![
        serde_json::from_value(json!({
            "name": "probe",
            "description": "probe tool",
            "inputSchema": {"type": "object"},
            "source": "static"
        }))
        .unwrap(),
    ]));
    request.system = Some(Arc::new(SystemPrompt::Text("system prompt".into())));
    Arc::new(request)
}

fn prepare_kind(request: Arc<ModelRequest>) -> EventKind {
    EventKind::ContextPrepare(ContextPrepareData {
        turn_id: "t1".into(),
        request_id: "r1".into(),
        through: 0,
        request,
        configuration: None,
        prompt: None,
        recovery: None,
        failure_chain: None,
    })
}

fn call_kind(request: Arc<ModelRequest>) -> EventKind {
    EventKind::ModelCall(ModelCallData {
        turn_id: "t1".into(),
        request_id: "r1".into(),
        request,
        configuration: None,
        prompt: None,
        failure_chain: None,
    })
}

fn model_content_kind(text: &str, output: Option<ProviderResponseOutput>) -> EventKind {
    EventKind::ModelContent(ModelContentData {
        turn_id: "t1".into(),
        request_id: "r1".into(),
        content: vec![MessagePart::Text {
            text: text.into(),
            start_time: None,
            end_time: None,
            provider_metadata: None,
        }],
        response_output: output,
    })
}

fn assistant_with_output(text: &str, output: Option<ProviderResponseOutput>) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text(text.into()),
        response_output: output,
    }
}

fn count_content_kind(connection: &Connection, session: &str, kind: &str) -> i64 {
    connection
        .query_row(
            "SELECT count(*) FROM timeline_content WHERE session_id=?1 AND kind=?2",
            params![session, kind],
            |row| row.get(0),
        )
        .unwrap()
}

async fn assert_query_parity(
    sqlite: &SqliteTimelineStore,
    memory: &MemoryTimelineStore,
    scope: &TimelineReadScope,
    spec: &QuerySpec,
) -> QueryOutput {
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
    actual.result
}

#[tokio::test]
async fn capability_snapshot_and_response_output_dedup_round_trip_and_query() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let memory = MemoryTimelineStore::default();
    for backend in [&*store as &dyn TimelineStore, &memory] {
        backend
            .create_session("v60", &SessionConfig::default())
            .await
            .unwrap();
    }

    let snapshot = capability_snapshot("deepseek-reasoner");
    let small_output = response_output("deepseek-reasoner", 16, "small");
    assert!(serde_json::to_string(&small_output).unwrap().len() <= 1024);
    let large_output = response_output("deepseek-reasoner", 1500, "unique-v60-response-needle");
    assert!(serde_json::to_string(&large_output).unwrap().len() > 1024);
    let draft_output = response_output("deepseek-reasoner", 1500, "trace-draft-only-output");
    assert!(serde_json::to_string(&draft_output).unwrap().len() > 1024);

    let first_request = sample_request(
        "deepseek-reasoner",
        Some(snapshot.clone()),
        vec![Message::text(Role::User, "hello")],
    );
    let trace_request = sample_request(
        "deepseek-reasoner",
        Some(snapshot.clone()),
        vec![Message::text(Role::User, "before trace")],
    );

    let mut seq1 = record(1, prepare_kind(first_request.clone()));
    seq1.trace = Some(TimelineTrace {
        event_id: seq1.event.id.clone(),
        original: EventDraft::new(prepare_kind(trace_request.clone())),
        steps: vec![TraceStep {
            handler: "before".into(),
            result: Some(EventDraft::new(prepare_kind(first_request.clone()))),
        }],
    });
    let seq2 = record(2, call_kind(first_request.clone()));
    let seq3 = record(
        3,
        model_content_kind("small reply", Some(small_output.clone())),
    );
    let mut seq4 = record(
        4,
        model_content_kind("large reply", Some(large_output.clone())),
    );
    seq4.trace = Some(TimelineTrace {
        event_id: seq4.event.id.clone(),
        original: EventDraft::new(model_content_kind(
            "draft large reply",
            Some(draft_output.clone()),
        )),
        steps: vec![TraceStep {
            handler: "before".into(),
            result: Some(EventDraft::new(model_content_kind(
                "large reply",
                Some(large_output.clone()),
            ))),
        }],
    });
    let second_request = sample_request(
        "deepseek-reasoner",
        Some(snapshot.clone()),
        vec![
            Message::text(Role::User, "hello"),
            assistant_with_output("large reply", Some(large_output.clone())),
            assistant_with_output("small reply", Some(small_output.clone())),
        ],
    );
    let seq5 = record(5, prepare_kind(second_request.clone()));
    let first_batch = vec![seq1, seq2, seq3, seq4, seq5];
    append(&store, key("v60", "main"), first_batch.clone())
        .await
        .unwrap();
    memory
        .append(
            key("v60", "main"),
            first_batch.clone(),
            Box::new(|result| result.unwrap()),
        )
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    // Reopen so the writer memo is cold and `matches_list` validates v60 refs
    // (`capability_snapshot` + `Node.response_output`) from SQLite.
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let seq6 = record(6, call_kind(second_request.clone()));
    store.take_node_loads();
    append(&store, key("v60", "main"), vec![seq6.clone()])
        .await
        .unwrap();
    let restart_loads = store.take_node_loads();
    assert_eq!(
        restart_loads.loads, 0,
        "matches_list should prove the stored v60 prefix without loading nodes: {restart_loads:?}"
    );
    assert_eq!(
        restart_loads.encoded, 0,
        "identical v60 request should reuse every stored node: {restart_loads:?}"
    );
    memory
        .append(
            key("v60", "main"),
            vec![seq6.clone()],
            Box::new(|result| result.unwrap()),
        )
        .unwrap();

    let mut expected_records = first_batch;
    expected_records.push(seq6);

    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(
        count_content_kind(&connection, "v60", "capability-snapshot"),
        1,
        "identical capability_snapshot across prepare, call, trace, and reopen deduplicates to one row"
    );
    assert_eq!(
        count_content_kind(&connection, "v60", "response-output"),
        2,
        "step/model-content and Message.response_output share one row, trace draft adds one, small stays inline"
    );
    let body_at = |sequence: i64| -> Value {
        let raw: String = connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id='v60' AND sequence=?1",
                [sequence],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    let wire1 = body_at(1);
    assert!(wire1["record"]["refs"]["capability_snapshot"].is_string());
    assert!(
        wire1["record"]["event"]["data"]["request"]
            .get("capabilitySnapshot")
            .is_none()
    );
    let wire3 = body_at(3);
    assert!(wire3["record"].get("response_output").is_none());
    assert!(
        wire3["record"]["event"]["data"]
            .get("response_output")
            .is_some()
    );
    let wire4 = body_at(4);
    assert!(wire4["record"]["response_output"].is_string());
    assert!(
        wire4["record"]["event"]["data"]
            .get("response_output")
            .is_none()
    );
    assert!(wire4["record"]["trace"]["original"]["response_output"].is_string());
    assert!(
        wire4["record"]["trace"]["original"]["event"]["data"]
            .get("response_output")
            .is_none()
    );
    drop(connection);

    let read_back = store_records(store.as_ref(), &key("v60", "main"), 1..=6)
        .await
        .unwrap();
    assert_eq!(read_back.len(), expected_records.len());
    for (actual, expected) in read_back.iter().zip(&expected_records) {
        assert_eq!(actual.event, expected.event);
        assert_eq!(
            serde_json::to_value(&actual.trace).unwrap(),
            serde_json::to_value(&expected.trace).unwrap()
        );
    }
    assert_eq!(
        serde_json::to_value(store.trace(&key("v60", "main"), 4).await.unwrap()).unwrap(),
        serde_json::to_value(&expected_records[3].trace).unwrap()
    );

    let scope = read_scope("v60", 6);
    for spec in [
        QuerySpec {
            filter: Some(QueryFilter::Present {
                value: QueryOperand::Field {
                    path: "data.request.capabilitySnapshot".into(),
                },
            }),
            select: QuerySelect::Fields {
                fields: vec![
                    "position.sequence".into(),
                    "data.request.capabilitySnapshot".into(),
                ],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "data.request.capabilitySnapshot.target.modelId".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value {
                    value: json!("deepseek-reasoner"),
                },
            }),
            select: QuerySelect::Fields {
                fields: vec!["data.request".into(), "data".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(QueryFilter::Present {
                value: QueryOperand::Field {
                    path: "data.response_output".into(),
                },
            }),
            select: QuerySelect::Fields {
                fields: vec![
                    "position.sequence".into(),
                    "data.response_output".into(),
                    "data".into(),
                ],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "data.response_output.modelId".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value {
                    value: json!("deepseek-reasoner"),
                },
            }),
            select: QuerySelect::Fields {
                fields: vec!["position.sequence".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        QuerySpec {
            filter: Some(QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "position.sequence".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value { value: json!(5) },
            }),
            select: QuerySelect::Fields {
                fields: vec!["data.request.messages[1].response_output".into()],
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
                        terms: vec!["unique-v60-response-needle".into()],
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
        let output = assert_query_parity(&store, &memory, &scope, &spec).await;
        let QueryOutput::Rows { rows } = output else {
            panic!("expected rows");
        };
        assert!(!rows.is_empty(), "query should match rows: {spec:?}");
    }

    let mut exported = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "v60", &mut exported)
        .await
        .unwrap();
    let exported = String::from_utf8(exported).unwrap();
    let header: Value = serde_json::from_str(exported.lines().next().unwrap()).unwrap();
    assert_eq!(header["store_format"], STORE_FORMAT);
    assert!(exported.contains("unique-v60-response-needle"));
    assert!(exported.contains("trace-draft-only-output"));

    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn unified_reachability_vacuum_fork_delete_and_corruption_refusal() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("src", &SessionConfig::default())
        .await
        .unwrap();

    let snapshot = capability_snapshot("deepseek-chat");
    let older_output = response_output("deepseek-chat", 1500, "older-parent-node-output");
    let latest_output = response_output("deepseek-chat", 1500, "fork-fts-response-needle");
    let trace_output = response_output("deepseek-chat", 1500, "trace-output-closure");
    let request = sample_request(
        "deepseek-chat",
        Some(snapshot),
        vec![
            assistant_with_output("turn 1", Some(older_output)),
            Message::text(Role::User, "follow up"),
            assistant_with_output("turn 2", Some(latest_output.clone())),
        ],
    );
    let mut seq1 = record(1, model_content_kind("reply", Some(latest_output)));
    seq1.trace = Some(TimelineTrace {
        event_id: seq1.event.id.clone(),
        original: EventDraft::new(model_content_kind("draft", Some(trace_output))),
        steps: vec![],
    });
    let seq2 = record(2, call_kind(request));
    let changes: Vec<Value> = (0..12)
        .map(|i| json!({"index": i, "blob": "z".repeat(512)}))
        .collect();
    let seq3 = record(
        3,
        EventKind::Extension(
            ExtensionEvent::new("rows", "array", json!({"changes": changes})).unwrap(),
        ),
    );
    let original = vec![seq1, seq2, seq3];
    append(&store, key("src", "main"), original.clone())
        .await
        .unwrap();
    let config = store.session_config_text("src").await.unwrap().unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    // Insert one unreachable row of each reclaimable kind plus one unreachable
    // `array-element` row (which sits outside `CANDIDATE_KINDS`).
    let connection = Connection::open(&database.0).unwrap();
    let unreachable_reclaimable = [
        (
            "node",
            r#"{"parent":null,"message":{"role":"user","content":"dead-node"}}"#,
        ),
        ("message", r#"{"role":"user","content":"dead-message"}"#),
        (
            "tools",
            r#"[{"name":"dead","description":"d","inputSchema":{"type":"object"},"source":"static"}]"#,
        ),
        ("system", r#""dead-system""#),
        (
            "capability-snapshot",
            r#"{"target":{"providerId":"p","modelId":"dead"},"capabilities":{"modalities":["text"],"toolCalling":true,"streaming":true,"structuredOutput":false,"vision":false,"audio":false,"reasoning":false,"contextWindow":1000,"maxOutputTokens":100}}"#,
        ),
        (
            "response-output",
            r#"{"modelId":"dead","endpoint":"e","items":[]}"#,
        ),
    ];
    for (kind, body) in unreachable_reclaimable {
        let hash = content_hash(kind, body);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('src',?1,?2,?3)",
                params![hash, kind, body],
            )
            .unwrap();
    }
    let dead_array_body = r#"{"array":"dead-array","index":0,"value":1}"#;
    let dead_array_hash = content_hash("array-element", dead_array_body);
    connection
        .execute(
            "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('src',?1,'array-element',?2)",
            params![dead_array_hash, dead_array_body],
        )
        .unwrap();
    drop(connection);

    let vacuumed = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(
        vacuumed.reclaimed.rows, 6,
        "all 6 unreachable top-level kinds must be reclaimed while array-element stays: {vacuumed:?}"
    );
    let second_vacuum = vacuum_store(database.0.clone()).unwrap();
    assert_eq!(second_vacuum.reclaimed.rows, 0);

    let connection = Connection::open(&database.0).unwrap();
    let dead_array_present: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_content WHERE session_id='src' AND hash=?1",
            [&dead_array_hash],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(dead_array_present, 1);
    drop(connection);

    // Fork `src` -> `fork`, verify FTS on `fork`, then delete `src` and verify
    // `fork` reads back and exports cleanly without `src`.
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store.fork_session("src", "fork", 3, &config).await.unwrap();
    let fork_fts = store
        .query(
            &read_scope("fork", 4),
            &QuerySpec {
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
                            terms: vec!["fork-fts-response-needle".into()],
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
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        )
        .await
        .unwrap();
    let QueryOutput::Rows { rows } = fork_fts.result else {
        panic!("expected FTS rows on fork");
    };
    assert_eq!(
        rows.len(),
        1,
        "fork must rehydrate externalized response_output when indexing FTS"
    );

    store.rollback_session("src").await.unwrap();
    let forked = store_records(store.as_ref(), &key("fork", "main"), 1..=3)
        .await
        .unwrap();
    for (actual, expected) in forked.iter().zip(&original) {
        assert_eq!(actual.event, expected.event);
        assert_eq!(
            serde_json::to_value(&actual.trace).unwrap(),
            serde_json::to_value(&expected.trace).unwrap()
        );
    }
    let mut exported = Vec::new();
    dim_app_server::storage::export_timeline(database.0.clone(), "fork", &mut exported)
        .await
        .unwrap();
    let exported = String::from_utf8(exported).unwrap();
    assert!(exported.contains("older-parent-node-output"));
    assert!(exported.contains("fork-fts-response-needle"));
    assert!(exported.contains("trace-output-closure"));
    store.close().await.unwrap();
    db.close().await.unwrap();

    assert_eq!(vacuum_store(database.0.clone()).unwrap().reclaimed.rows, 0);

    // Tampering or deleting reachable `capability-snapshot`, `response-output`,
    // or `array-element` rows must be refused by both `read` and `vacuum_store`.
    for kind in ["capability-snapshot", "response-output", "array-element"] {
        let connection = Connection::open(&database.0).unwrap();
        let (hash, saved_body): (String, String) = connection
            .query_row(
                "SELECT hash, body FROM timeline_content WHERE session_id='fork' AND kind=?1 LIMIT 1",
                [kind],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE timeline_content SET body='{\"corrupted\":true}' WHERE session_id='fork' AND hash=?1",
                [&hash],
            )
            .unwrap();
        drop(connection);

        let vacuum_err = vacuum_store(database.0.clone())
            .expect_err("vacuum must refuse hash-mismatched reachable content");
        assert!(
            vacuum_err.to_string().contains("hash mismatch"),
            "{kind}: {vacuum_err}"
        );
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            store_records(store.as_ref(), &key("fork", "main"), 1..=3)
                .await
                .is_err(),
            "read must refuse hash-mismatched {kind}"
        );
        store.close().await.unwrap();
        db.close().await.unwrap();

        let connection = Connection::open(&database.0).unwrap();
        connection
            .execute(
                "DELETE FROM timeline_content WHERE session_id='fork' AND hash=?1",
                [&hash],
            )
            .unwrap();
        drop(connection);

        let vacuum_missing = vacuum_store(database.0.clone())
            .expect_err("vacuum must refuse missing reachable content");
        assert!(
            vacuum_missing.to_string().contains("does not hold"),
            "{kind}: {vacuum_missing}"
        );
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            store_records(store.as_ref(), &key("fork", "main"), 1..=3)
                .await
                .is_err(),
            "read must refuse missing {kind}"
        );
        store.close().await.unwrap();
        db.close().await.unwrap();

        let connection = Connection::open(&database.0).unwrap();
        connection
            .execute(
                "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('fork',?1,?2,?3)",
                params![hash, kind, saved_body],
            )
            .unwrap();
        drop(connection);
    }

    // Validly hashed targets of the wrong kind must be refused by both `read`
    // and `vacuum_store` without deleting any content row (including the
    // original unreferenced target). Covers:
    // 1. Shared wrong-kind target (`refs.capability_snapshot` -> live `response-output`)
    // 2. Unshared wrong-kind target (`refs.capability_snapshot` -> unused valid `response-output`)
    // 3. Child-edge wrong-kind target (`Node.response_output` -> valid `capability-snapshot`)
    // 4. Array-locator wrong-kind target (`timeline_array_elements.content_ref` -> unused valid `response-output`)
    {
        let connection = Connection::open(&database.0).unwrap();
        let unshared_resp_body = r#"{"modelId":"wrong-kind","endpoint":"e","items":[]}"#;
        let unshared_resp_hash = content_hash("response-output", unshared_resp_body);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('fork',?1,'response-output',?2)",
                params![unshared_resp_hash, unshared_resp_body],
            )
            .unwrap();
        let live_resp_hash: String = connection
            .query_row(
                "SELECT hash FROM timeline_content WHERE session_id='fork' AND kind='response-output' AND hash!=?1 LIMIT 1",
                [&unshared_resp_hash],
                |row| row.get(0),
            )
            .unwrap();
        let cap_hash: String = connection
            .query_row(
                "SELECT hash FROM timeline_content WHERE session_id='fork' AND kind='capability-snapshot' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let seq2_body: String = connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id='fork' AND sequence=2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let snapshot_rows = |conn: &Connection| -> Vec<String> {
            conn.prepare("SELECT hash || '|' || kind || '|' || body FROM timeline_content WHERE session_id='fork' ORDER BY hash")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let baseline_content = snapshot_rows(&connection);

        for wrong_target in [&live_resp_hash, &unshared_resp_hash] {
            connection
                .execute(
                    "UPDATE timeline_events SET body=json_set(body,'$.record.refs.capability_snapshot',?1) WHERE session_id='fork' AND sequence=2",
                    [wrong_target],
                )
                .unwrap();
            let err = vacuum_store(database.0.clone()).expect_err(
                "vacuum must refuse capability_snapshot pointing to wrong content kind",
            );
            assert!(
                err.to_string().contains("expected")
                    || err.to_string().contains("referenced as both"),
                "wrong-kind vacuum error: {err}"
            );
            assert_eq!(
                snapshot_rows(&connection),
                baseline_content,
                "refused vacuum must leave every content row (including original capability-snapshot) intact"
            );
            let db = SqliteStorage::open(database.0.clone()).unwrap();
            let store = SqliteTimelineStore::new(db.clone());
            assert!(
                store_records(store.as_ref(), &key("fork", "main"), 2..=2)
                    .await
                    .is_err(),
                "read must refuse capability_snapshot pointing to wrong content kind"
            );
            store.close().await.unwrap();
            db.close().await.unwrap();
        }
        connection
            .execute(
                "UPDATE timeline_events SET body=?1 WHERE session_id='fork' AND sequence=2",
                [&seq2_body],
            )
            .unwrap();

        // Node child-edge wrong kind: re-hashed valid `node` whose `$.response_output`
        // points to `cap_hash` (`capability-snapshot`).
        let bad_node_body = serde_json::to_string(&json!({
            "parent": Value::Null,
            "message": {"role": "assistant", "content": "bad edge"},
            "response_output": cap_hash,
        }))
        .unwrap();
        let bad_node_hash = content_hash("node", &bad_node_body);
        connection
            .execute(
                "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('fork',?1,'node',?2)",
                params![bad_node_hash, bad_node_body],
            )
            .unwrap();
        let with_bad_node = snapshot_rows(&connection);
        connection
            .execute(
                "UPDATE timeline_events SET body=json_set(body,'$.record.refs.list',?1,'$.record.refs.length',1) WHERE session_id='fork' AND sequence=2",
                [&bad_node_hash],
            )
            .unwrap();
        assert!(
            vacuum_store(database.0.clone()).is_err(),
            "vacuum must refuse Node.response_output pointing to wrong content kind"
        );
        assert_eq!(
            snapshot_rows(&connection),
            with_bad_node,
            "refused vacuum on bad node edge must leave every content row intact"
        );
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            store_records(store.as_ref(), &key("fork", "main"), 2..=2)
                .await
                .is_err(),
            "read must refuse Node.response_output pointing to wrong content kind"
        );
        store.close().await.unwrap();
        db.close().await.unwrap();
        connection
            .execute(
                "UPDATE timeline_events SET body=?1 WHERE session_id='fork' AND sequence=2",
                [&seq2_body],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM timeline_content WHERE session_id='fork' AND hash=?1",
                [&bad_node_hash],
            )
            .unwrap();

        // Array-locator wrong kind: point element 0's `content_ref` to `unshared_resp_hash`.
        let orig_elem_ref: String = connection
            .query_row(
                "SELECT content_ref FROM timeline_array_elements WHERE session_id='fork' AND element_index=0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE timeline_array_elements SET content_ref=?1 WHERE session_id='fork' AND element_index=0",
                [&unshared_resp_hash],
            )
            .unwrap();
        assert!(
            vacuum_store(database.0.clone()).is_err(),
            "vacuum must refuse array locator pointing to wrong content kind"
        );
        assert_eq!(
            snapshot_rows(&connection),
            baseline_content,
            "refused vacuum on bad array locator must leave every content row intact"
        );
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            store_records(store.as_ref(), &key("fork", "main"), 3..=3)
                .await
                .is_err(),
            "read must refuse array locator pointing to wrong content kind"
        );
        store.close().await.unwrap();
        db.close().await.unwrap();
        connection
            .execute(
                "UPDATE timeline_array_elements SET content_ref=?1 WHERE session_id='fork' AND element_index=0",
                [&orig_elem_ref],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM timeline_content WHERE session_id='fork' AND hash=?1",
                [&unshared_resp_hash],
            )
            .unwrap();
        drop(connection);

        // Restoring original references leaves the store healthy and readable.
        assert_eq!(vacuum_store(database.0.clone()).unwrap().reclaimed.rows, 0);
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let restored = store_records(store.as_ref(), &key("fork", "main"), 1..=3)
            .await
            .unwrap();
        assert_eq!(restored[1].event, original[1].event);
        store.close().await.unwrap();
        db.close().await.unwrap();
    }

    // Dual-present corruption (both reference and inline field) must be refused
    // by both `read` and `query`.
    for (sequence, sql) in [
        (
            1i64,
            "UPDATE timeline_events SET body=json_set(body,'$.record.event.data.response_output',json('{\"modelId\":\"m\",\"endpoint\":\"e\",\"items\":[]}')) WHERE session_id='fork' AND sequence=1",
        ),
        (
            2i64,
            "UPDATE timeline_events SET body=json_set(body,'$.record.event.data.request.capabilitySnapshot',json('{\"target\":{\"providerId\":\"p\",\"modelId\":\"m\"},\"capabilities\":{\"modalities\":[\"text\"],\"toolCalling\":true,\"streaming\":true,\"structuredOutput\":false,\"vision\":false,\"audio\":false,\"reasoning\":false,\"contextWindow\":1000,\"maxOutputTokens\":100}}')) WHERE session_id='fork' AND sequence=2",
        ),
    ] {
        let connection = Connection::open(&database.0).unwrap();
        let original_body: String = connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id='fork' AND sequence=?1",
                [sequence],
                |row| row.get(0),
            )
            .unwrap();
        connection.execute(sql, []).unwrap();
        drop(connection);

        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        assert!(
            store_records(
                store.as_ref(),
                &key("fork", "main"),
                sequence as u64..=sequence as u64,
            )
            .await
            .is_err(),
            "read must refuse dual inline+ref corruption at seq {sequence}"
        );
        let field = if sequence == 1 {
            "data.response_output"
        } else {
            "data.request.capabilitySnapshot"
        };
        assert!(
            store
                .query(
                    &read_scope("fork", 3),
                    &QuerySpec {
                        filter: None,
                        select: QuerySelect::Fields {
                            fields: vec![field.into()],
                        },
                        group_by: vec![],
                        pick: None,
                        order_by: vec![],
                    },
                    Some(&QueryPage {
                        limit: NonZeroU64::new(10).unwrap(),
                        after: None,
                    }),
                )
                .await
                .is_err(),
            "query must refuse dual inline+ref corruption at seq {sequence}"
        );
        store.close().await.unwrap();
        db.close().await.unwrap();

        let connection = Connection::open(&database.0).unwrap();
        connection
            .execute(
                "UPDATE timeline_events SET body=?1 WHERE session_id='fork' AND sequence=?2",
                params![original_body, sequence],
            )
            .unwrap();
        drop(connection);
    }
}

#[tokio::test]
async fn column_header_latest_snapshot_hits_checkpoint_without_reading_anchor_body() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("snap", &SessionConfig::default())
        .await
        .unwrap();
    for entry in [
        record(
            1,
            EventKind::InputMessage(InputMessageData::text("before compaction", None)),
        ),
        record(
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "event-1".into(),
            }),
        ),
        record(
            3,
            EventKind::InputMessage(InputMessageData::text("after compaction", None)),
        ),
        record(4, EventKind::ContextCompact(ContextCompactData {})),
        record(
            5,
            EventKind::ContextCompaction(completed("event-4", "checkpoint summary", 4)),
        ),
        record(
            6,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "event-3".into(),
            }),
        ),
    ] {
        append(&store, key("snap", "main"), vec![entry])
            .await
            .unwrap();
    }

    let timeline = Timeline::restore(
        rutis::Ctx::root().unwrap(),
        key("snap", "main"),
        vec![],
        store.clone(),
    )
    .await
    .unwrap();
    let renderer = HistoryRenderer::default();
    let (full, _) = renderer.rendered_context(&timeline, 6).await.unwrap();
    let checkpoint = renderer
        .stream_checkpoint(&timeline, 4, "event-4", 1)
        .await
        .unwrap();
    let anchor = full
        .events
        .iter()
        .find(|event| event.id == "event-5")
        .unwrap();
    let saved = renderer
        .snapshot_from_checkpoint(&checkpoint, anchor)
        .unwrap();
    timeline.save_snapshot(saved.clone()).await.unwrap();
    dim_agent_runtime::core::close_timeline(&timeline)
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    // Strip `id` and `sequence` from the anchor's JSON body: `latest_snapshot`
    // must still match strictly from header columns without parsing `e.body`.
    let connection = Connection::open(&database.0).unwrap();
    let anchor_body: String = connection
        .query_row(
            "SELECT body FROM timeline_events WHERE session_id='snap' AND sequence=5",
            [],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE timeline_events SET body=json_remove(body,'$.record.event.id','$.record.event.sequence') WHERE session_id='snap' AND sequence=5",
            [],
        )
        .unwrap();
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    assert_eq!(
        store
            .latest_snapshot(&key("snap", "main"), 6, INTERPRETER)
            .await
            .unwrap(),
        Some(saved),
        "latest_snapshot must validate the anchor from columns without reading e.body"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();

    // Restore seq 5's body and corrupt seq 1 (before resume=4): `context` must
    // hit the saved checkpoint at seq 4 instead of silently replaying seq 1.
    let connection = Connection::open(&database.0).unwrap();
    connection
        .execute(
            "UPDATE timeline_events SET body=?1 WHERE session_id='snap' AND sequence=5",
            [&anchor_body],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE timeline_events SET body='{\"encoding\":\"event\",\"record\":{\"corrupt\":true}}' WHERE session_id='snap' AND sequence=1",
            [],
        )
        .unwrap();
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let timeline = Timeline::restore(
        rutis::Ctx::root().unwrap(),
        key("snap", "main"),
        vec![],
        store.clone(),
    )
    .await
    .unwrap();
    let accelerated = renderer.context(&timeline, 6).await.unwrap();
    let resumed = accelerated
        .checkpoint
        .as_ref()
        .expect("recovery must actually hit the saved checkpoint instead of full replay");
    assert_eq!(resumed.resume.sequence, 4);
    assert_eq!(resumed.resume.event_id, "event-4");
    assert_eq!(
        context_messages(
            &accelerated,
            &project_context_history(&accelerated).unwrap()
        )
        .into_iter()
        .map(Arc::unwrap_or_clone)
        .collect::<Vec<_>>(),
        vec![
            summary_message("checkpoint summary"),
            Message::text(Role::User, "after compaction"),
        ]
    );
    assert!(
        renderer.replay_context(&timeline, 6).await.is_err(),
        "full replay without checkpoint fails on corrupted seq 1, proving context() used the snapshot"
    );
    dim_agent_runtime::core::close_timeline(&timeline)
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
async fn a_format_59_store_with_inline_capability_snapshot_and_response_output_upgrades_in_place() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("v59", &SessionConfig::default())
        .await
        .unwrap();

    let snapshot = capability_snapshot("deepseek-reasoner");
    let large_output = response_output("deepseek-reasoner", 1500, "legacy-v59-inline-output");
    let legacy_request = sample_request(
        "deepseek-reasoner",
        Some(snapshot.clone()),
        vec![
            Message::text(Role::User, "legacy question"),
            assistant_with_output("legacy answer", Some(large_output.clone())),
        ],
    );
    let seq1 = record(
        1,
        model_content_kind("legacy answer", Some(large_output.clone())),
    );
    let seq2 = record(2, prepare_kind(legacy_request.clone()));
    append(&store, key("v59", "main"), vec![seq1.clone(), seq2.clone()])
        .await
        .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();

    // Rewrite stored rows into exact v59 encoding: inline `capabilitySnapshot`
    // in `event.data.request`, inline `response_output` in `step/model-content`,
    // and inline `Message.response_output` inside `Node.message`, with marker 59.
    let connection = Connection::open(&database.0).unwrap();
    connection
        .execute_batch(
            "DROP TABLE agent_store_format;
             CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 59));
             INSERT INTO agent_store_format VALUES (59);",
        )
        .unwrap();
    let mut seq1_wire: Value = serde_json::from_str(
        &connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id='v59' AND sequence=1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    seq1_wire["record"]
        .as_object_mut()
        .unwrap()
        .remove("response_output");
    seq1_wire["record"]["event"]["data"]["response_output"] =
        serde_json::to_value(&large_output).unwrap();
    connection
        .execute(
            "UPDATE timeline_events SET body=?1 WHERE session_id='v59' AND sequence=1",
            [seq1_wire.to_string()],
        )
        .unwrap();

    // Rebuild v59 nodes with inline `Message.response_output` and remove v60 content rows.
    connection
        .execute(
            "DELETE FROM timeline_content WHERE session_id='v59' AND kind IN ('node','capability-snapshot','response-output')",
            [],
        )
        .unwrap();
    let node0_body = serde_json::to_string(&json!({
        "parent": Value::Null,
        "message": legacy_request.messages[0],
    }))
    .unwrap();
    let node0_hash = content_hash("node", &node0_body);
    let node1_body = serde_json::to_string(&json!({
        "parent": node0_hash,
        "message": legacy_request.messages[1],
    }))
    .unwrap();
    let node1_hash = content_hash("node", &node1_body);
    for (hash, body) in [(&node0_hash, &node0_body), (&node1_hash, &node1_body)] {
        connection
            .execute(
                "INSERT INTO timeline_content(session_id,hash,kind,body) VALUES ('v59',?1,'node',?2)",
                params![hash, body],
            )
            .unwrap();
    }
    let mut seq2_wire: Value = serde_json::from_str(
        &connection
            .query_row(
                "SELECT body FROM timeline_events WHERE session_id='v59' AND sequence=2",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
    )
    .unwrap();
    seq2_wire["record"]["refs"]["list"] = json!(node1_hash);
    seq2_wire["record"]["refs"]
        .as_object_mut()
        .unwrap()
        .remove("capability_snapshot");
    seq2_wire["record"]["event"]["data"]["request"]["capabilitySnapshot"] =
        serde_json::to_value(&snapshot).unwrap();
    connection
        .execute(
            "UPDATE timeline_events SET body=?1 WHERE session_id='v59' AND sequence=2",
            [seq2_wire.to_string()],
        )
        .unwrap();

    let events_before = rows(&connection, "timeline_events");
    let content_before = rows(&connection, "timeline_content");
    let business_before: Vec<_> = BUSINESS_TABLES
        .iter()
        .map(|table| (*table, rows(&connection, table)))
        .collect();
    assert_eq!(marker(&connection), [59]);
    drop(connection);

    let db = SqliteStorage::open(database.0.clone()).unwrap();
    assert_eq!(db.upgraded_from(), Some(59));
    let store = SqliteTimelineStore::new(db.clone());
    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(marker(&connection), [i64::from(STORE_FORMAT)]);
    assert_eq!(schema(&connection), schema_of(STORE_FORMAT));
    assert_eq!(
        rows(&connection, "timeline_events"),
        events_before,
        "v59 -> v60 marker step must not rewrite any existing timeline_events row"
    );
    assert_eq!(
        rows(&connection, "timeline_content"),
        content_before,
        "v59 -> v60 marker step must not rewrite any existing timeline_content row"
    );
    for (table, expected) in &business_before {
        assert_eq!(
            rows(&connection, table),
            *expected,
            "{table} must not change"
        );
    }
    drop(connection);

    // Legacy v59 inline rows must decode and query identically.
    let read_legacy = store_records(store.as_ref(), &key("v59", "main"), 1..=2)
        .await
        .unwrap();
    assert_eq!(read_legacy[0].event, seq1.event);
    assert_eq!(read_legacy[1].event, seq2.event);
    let legacy_query = store
        .query(
            &read_scope("v59", 2),
            &QuerySpec {
                filter: Some(QueryFilter::Present {
                    value: QueryOperand::Field {
                        path: "data.request.capabilitySnapshot".into(),
                    },
                }),
                select: QuerySelect::Fields {
                    fields: vec![
                        "data.request.capabilitySnapshot.target.modelId".into(),
                        "data.request".into(),
                    ],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        )
        .await
        .unwrap();
    let QueryOutput::Rows { rows: query_rows } = legacy_query.result else {
        panic!("expected rows");
    };
    assert_eq!(query_rows.len(), 1);
    assert_eq!(
        query_rows[0].values[0],
        dim_agent_runtime::QueryValue::Value {
            value: json!("deepseek-reasoner")
        }
    );

    // Appending a new v60 request extending the legacy v59 prefix reuses the
    // legacy v59 prefix node and externalizes its own capability_snapshot and
    // new large response_output.
    let extended_output = response_output("deepseek-reasoner", 1500, "new-v60-output");
    let extended_request = sample_request(
        "deepseek-reasoner",
        Some(snapshot),
        vec![
            Message::text(Role::User, "legacy question"),
            assistant_with_output("legacy answer", Some(large_output)),
            Message::text(Role::User, "new v60 turn"),
            assistant_with_output("new v60 answer", Some(extended_output)),
        ],
    );
    let seq3 = record(3, call_kind(extended_request));
    append(&store, key("v59", "main"), vec![seq3.clone()])
        .await
        .unwrap();

    let all = store_records(store.as_ref(), &key("v59", "main"), 1..=3)
        .await
        .unwrap();
    assert_eq!(all[0].event, seq1.event);
    assert_eq!(all[1].event, seq2.event);
    assert_eq!(all[2].event, seq3.event);

    let connection = Connection::open(&database.0).unwrap();
    assert_eq!(
        count_content_kind(&connection, "v59", "capability-snapshot"),
        1
    );
    assert_eq!(count_content_kind(&connection, "v59", "response-output"), 1);
    assert_eq!(
        count_content_kind(&connection, "v59", "node"),
        4,
        "v60 append reuses the 2 legacy v59 prefix nodes and writes only 2 new tail nodes"
    );
    drop(connection);

    store.close().await.unwrap();
    db.close().await.unwrap();
    assert_eq!(vacuum_store(database.0.clone()).unwrap().reclaimed.rows, 0);
}
