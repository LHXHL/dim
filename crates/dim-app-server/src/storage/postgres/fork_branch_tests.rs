use super::timeline::append_batch;
use super::{PostgresStorage, session};
use crate::protocol::SessionOrigin;
use crate::storage::fork_chain::{ForkFacts, ForkPoint};
use dim_agent_runtime::{SessionConfig, StoredEvent, TimelineKey};
use dim_agent_types::{
    AgentEvent, BranchCreateAt, BranchCreateData, BranchSource, BranchStartData, EventKind,
    ExecEndedData, ExecStartedData, ExecStatus, ExtensionEvent, InputMessageData, InputMode,
    Message, ModelCallData, ModelRequest, ROOT_BRANCH_ID, Role, ToolResult, TurnEndData,
    TurnStartData,
};
use std::collections::BTreeMap;
use std::sync::Arc;

async fn isolated_schema() -> (Arc<PostgresStorage>, String) {
    let config =
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    let admin = PostgresStorage::open_url_file(std::path::Path::new(&config))
        .await
        .unwrap();
    let schema = format!("fork_branch_{}", uuid::Uuid::new_v4().simple());
    let admin_client = admin.client().await.unwrap();
    admin_client
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let connection = std::fs::read_to_string(config).unwrap();
    let mut url = url::Url::parse(connection.trim()).expect("expected a PostgreSQL URI");
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let pg = PostgresStorage::open(url.as_str()).await.unwrap();
    (pg, schema)
}

fn event(id: &str, sequence: u64, kind: EventKind) -> StoredEvent {
    StoredEvent {
        event: Arc::new(AgentEvent {
            id: id.into(),
            sequence,
            create_at: sequence,
            tags: None,
            parent_call_id: None,
            kind,
        }),
        trace: None,
        batch_end: sequence,
    }
}

fn extension(domain: &str, name: &str, data: serde_json::Value) -> EventKind {
    EventKind::Extension(ExtensionEvent::new(domain, name, data).expect("extension key"))
}

async fn append(pg: &PostgresStorage, key: &TimelineKey, events: Vec<StoredEvent>) {
    let mut client = pg.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    append_batch(&tx, key, &events).await.unwrap();
    tx.commit().await.unwrap();
}

async fn bodies(
    client: &tokio_postgres::Client,
    session: &str,
    kind: &str,
) -> Vec<serde_json::Value> {
    client
        .query(
            &format!(
                "SELECT (convert_from(p.body,'UTF8')::jsonb)::text FROM timeline_events e \
                 JOIN timeline_payloads p USING(session_id,branch_id,sequence) \
                 WHERE e.session_id='{session}' AND e.kind='{kind}' ORDER BY e.sequence"
            ),
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| serde_json::from_str(&row.get::<_, String>(0)).expect("stored payload is JSON"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
async fn a_branch_fork_flattens_the_chain_and_settles_unfinished_ancestor_work() {
    let (pg, schema) = isolated_schema().await;
    let config = serde_json::to_string(&SessionConfig {
        cwd: "/tmp".into(),
        ..Default::default()
    })
    .unwrap();
    let mut client = pg.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    session::insert_session(&pg, &tx, "source", &config, None, SessionOrigin::Client)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let main = TimelineKey {
        session_id: "source".into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let child = TimelineKey {
        session_id: "source".into(),
        branch_id: "child".into(),
    };
    let request = Arc::new(ModelRequest::new(
        "provider",
        "model",
        vec![Message::text(Role::User, "edited question")],
    ));
    let mut wake = event(
        "main-9",
        9,
        EventKind::InputMessage(InputMessageData::text("task done", None)),
    );
    wake.event = Arc::new(AgentEvent {
        tags: Some(vec!["exec-wake-result:main-8".into()]),
        ..Arc::unwrap_or_clone(wake.event)
    });
    append(
        &pg,
        &main,
        vec![
            event(
                "main-1",
                1,
                extension(
                    "host-config",
                    "created",
                    serde_json::json!({"settings": {"tools": null}}),
                ),
            ),
            event(
                "main-2",
                2,
                EventKind::InputMessage(InputMessageData::text("kept question", None)),
            ),
            event(
                "main-3",
                3,
                EventKind::TurnStart(TurnStartData {
                    turn_id: "t1".into(),
                }),
            ),
            event(
                "main-4",
                4,
                EventKind::Text(dim_agent_types::TextData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    delta: "answer".into(),
                }),
            ),
            event(
                "queued",
                5,
                EventKind::InputMessage(InputMessageData::text(
                    "queued before the cut",
                    Some(InputMode::Queue),
                )),
            ),
            event(
                "main-6",
                6,
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "call-running".into(),
                    task_id: "running".into(),
                    description: "sleep".into(),
                    title: None,
                    output_path: String::new(),
                    env: None,
                }),
            ),
            event(
                "main-7",
                7,
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "call-done".into(),
                    task_id: "done".into(),
                    description: "build".into(),
                    title: None,
                    output_path: String::new(),
                    env: None,
                }),
            ),
            event(
                "main-8",
                8,
                EventKind::ExecEnded(ExecEndedData {
                    task_id: "done".into(),
                    status: ExecStatus::Completed,
                    result: ToolResult::text("built"),
                }),
            ),
            wake,
            event(
                "main-10",
                10,
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "call-unposted".into(),
                    task_id: "unposted".into(),
                    description: "test".into(),
                    title: None,
                    output_path: String::new(),
                    env: None,
                }),
            ),
            event(
                "main-11",
                11,
                EventKind::ExecEnded(ExecEndedData {
                    task_id: "unposted".into(),
                    status: ExecStatus::Completed,
                    result: ToolResult::text("tested"),
                }),
            ),
            event(
                "main-12",
                12,
                EventKind::BranchCreate(BranchCreateData {
                    at: BranchCreateAt::Sequence { sequence: 12 },
                    source: BranchSource::User {
                        operation_id: "operation".into(),
                    },
                    branch: "child".into(),
                    prompt: "child prompt".into(),
                    title: None,
                    creation_key: None,
                    replace: true,
                }),
            ),
            event(
                "main-13",
                13,
                extension(
                    "host-config",
                    "updated",
                    serde_json::json!({"settings": {"tools": ["read"]}}),
                ),
            ),
        ],
    )
    .await;
    append(
        &pg,
        &child,
        vec![
            event(
                "child-1",
                1,
                EventKind::BranchStart(BranchStartData {
                    parent: Some(ROOT_BRANCH_ID.into()),
                    create_event: Some(12),
                }),
            ),
            event(
                "child-2",
                2,
                EventKind::InputMessage(InputMessageData::text("edited question", None)),
            ),
            event(
                "child-3",
                3,
                extension(
                    "host-config",
                    "adopted",
                    serde_json::json!({"separated": true, "version": 13, "tools": null}),
                ),
            ),
            event(
                "child-4",
                4,
                EventKind::TurnStart(TurnStartData {
                    turn_id: "t2".into(),
                }),
            ),
            event(
                "child-5",
                5,
                EventKind::ModelCall(ModelCallData {
                    turn_id: "t2".into(),
                    request_id: "r2".into(),
                    request,
                    configuration: None,
                    prompt: None,
                    failure_chain: None,
                }),
            ),
            event(
                "child-6",
                6,
                EventKind::TurnEnd(TurnEndData {
                    turn_id: "t2".into(),
                    outcome: dim_agent_types::TurnOutcome::Completed {
                        reason: "end_turn".into(),
                    },
                }),
            ),
        ],
    )
    .await;

    let mut facts = ForkFacts::default();
    facts.consumed_inputs.insert("main-2".into());
    facts.consumed_inputs.insert("main-9".into());
    facts.unfinished_execs.insert("running".into());
    facts.unfinished_execs.insert("unposted".into());
    let mut host_updates = BTreeMap::new();
    let update: AgentEvent = serde_json::from_value(serde_json::json!({
        "id": "main-13",
        "sequence": 13,
        "create_at": 13,
        "type": "host-config",
        "name": "updated",
        "data": {"settings": {"tools": ["read"]}}
    }))
    .unwrap();
    host_updates.insert(13, update);
    facts.host_updates = host_updates;

    let segments = vec![(ROOT_BRANCH_ID.to_owned(), 12), ("child".to_owned(), 6)];
    pg.fork_session(
        "source",
        "fork",
        ForkPoint::Branch(&segments, &facts),
        &config,
        false,
    )
    .await
    .unwrap();

    let client = pg.client().await.unwrap();
    let kinds: Vec<String> = client
        .query(
            "SELECT kind FROM timeline_events WHERE session_id='fork' ORDER BY sequence",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        kinds,
        vec![
            "host-config/created",
            "input/message",
            "turn/start",
            "step/text",
            "exec/started",
            "exec/ended",
            "input/message",
            "turn/end",
            "branch/start",
            "input/message",
            "host-config/updated",
            "host-config/adopted",
            "turn/start",
            "model/call",
            "turn/end",
            "session/forked",
        ],
        "the fork keeps the chain, drops unfinished ancestor work, and closes the cut turn"
    );
    let adopted = bodies(&client, "fork", "host-config/adopted").await;
    assert_eq!(
        adopted[0]["data"]["version"], 11,
        "the adopted version names the copied update, not its source sequence"
    );
    let updates = bodies(&client, "fork", "host-config/updated").await;
    assert_eq!(updates[0]["data"]["settings"]["tools"][0], "read");
    let queued: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM timeline_payloads WHERE session_id='fork' \
             AND convert_from(body,'UTF8')::jsonb->'data'->>'mode'='queue'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(queued, 0, "an unconsumed ancestor input is dropped");
    let execs: Vec<String> = client
        .query(
            "SELECT convert_from(p.body,'UTF8')::jsonb->'data'->>'task_id' \
             FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence) \
             WHERE e.session_id='fork' AND e.kind LIKE 'exec/%' ORDER BY e.sequence",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        execs,
        vec!["done", "done"],
        "a finished, woken command stays; running and unwoken ones do not"
    );
    let parent: Option<String> = client
        .query_one(
            "SELECT convert_from(p.body,'UTF8')::jsonb->'data'->>'parent' \
             FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence) \
             WHERE e.session_id='fork' AND e.kind='branch/start'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(parent.is_none(), "the copied opening names no parent");
    let cut_turn: String = client
        .query_one(
            "SELECT convert_from(p.body,'UTF8')::jsonb->'data'->>'turn_id' \
             FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence) \
             WHERE e.session_id='fork' AND e.kind='turn/end' ORDER BY e.sequence LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        cut_turn, "t1",
        "the cut turn is closed before the child opens"
    );
    let branches: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM timeline_branches WHERE session_id='fork'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(branches, 1);
    let others: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM timeline_events WHERE session_id='fork' AND branch_id<>'main'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(others, 0);
    let copied: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM timeline_request_content WHERE session_id='fork'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let source: i64 = client
        .query_one(
            "SELECT COUNT(*) FROM timeline_request_content WHERE session_id='source'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(source > 0, "the source stores request content");
    assert_eq!(copied, source, "the chain's request content is copied");
    let head: i64 = client
        .query_one(
            "SELECT sequence FROM timeline_branches WHERE session_id='fork' AND branch_id='main'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(head, kinds.len() as i64);

    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

fn traced_change(label: &str) -> EventKind {
    let changes = (0..20)
        .map(|index| dim_agent_types::PromptChange::Set {
            entry: dim_agent_types::PromptEntry {
                source: format!("{label}-{index}"),
                version: "v1".into(),
                body: format!("{label} {}", "b".repeat(240)),
                scope: dim_agent_types::PromptScope::Branch {
                    timeline: ROOT_BRANCH_ID.into(),
                },
                delivery: dim_agent_types::PromptDelivery::Context,
                order: index,
            },
        })
        .collect();
    EventKind::PromptChanged(dim_agent_types::PromptChangedData {
        timeline: ROOT_BRANCH_ID.into(),
        revision: label.into(),
        previous: None,
        reason: dim_agent_types::PromptChangeReason::Refresh,
        changes,
        inputs: vec![],
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable PostgreSQL database via DIM_TEST_POSTGRES_URL_FILE"]
async fn a_branch_fork_keeps_the_arrays_its_trace_drafts_carry() {
    let (pg, schema) = isolated_schema().await;
    let config = serde_json::to_string(&SessionConfig {
        cwd: "/tmp".into(),
        ..Default::default()
    })
    .unwrap();
    let mut client = pg.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    session::insert_session(&pg, &tx, "source", &config, None, SessionOrigin::Client)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let draft = |label: &str| dim_agent_types::EventDraft {
        id: None,
        tags: None,
        parent_call_id: None,
        kind: traced_change(label),
    };
    let traced = StoredEvent {
        event: Arc::new(AgentEvent {
            id: "traced".into(),
            sequence: 1,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: traced_change("committed"),
        }),
        trace: Some(dim_agent_runtime::TimelineTrace {
            event_id: "traced".into(),
            original: draft("original"),
            steps: vec![dim_agent_runtime::TraceStep {
                handler: "rewritten".into(),
                result: Some(draft("step")),
            }],
        }),
        batch_end: 1,
    };
    let main = TimelineKey {
        session_id: "source".into(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    append(
        &pg,
        &main,
        vec![
            traced,
            event(
                "create",
                2,
                EventKind::BranchCreate(BranchCreateData {
                    at: BranchCreateAt::Sequence { sequence: 1 },
                    source: BranchSource::User {
                        operation_id: "edit".into(),
                    },
                    branch: "child".into(),
                    prompt: "edited".into(),
                    title: None,
                    creation_key: None,
                    replace: true,
                }),
            ),
        ],
    )
    .await;
    let child = TimelineKey {
        session_id: "source".into(),
        branch_id: "child".into(),
    };
    append(
        &pg,
        &child,
        vec![event(
            "child-1",
            1,
            EventKind::BranchStart(BranchStartData {
                parent: Some(ROOT_BRANCH_ID.into()),
                create_event: Some(2),
            }),
        )],
    )
    .await;
    pg.fork_session(
        "source",
        "fork",
        ForkPoint::Branch(
            &[(ROOT_BRANCH_ID.into(), 1), ("child".into(), 1)],
            &ForkFacts::default(),
        ),
        &config,
        false,
    )
    .await
    .unwrap();
    let trace = |session: &'static str| {
        let client = &client;
        async move {
            let row = client
                .query_one(
                    "SELECT e.trace FROM timeline_events e \
                     WHERE e.session_id=$1 AND e.kind='prompt/changed'",
                    &[&session],
                )
                .await
                .unwrap();
            row.get::<_, Option<Vec<u8>>>(0)
        }
    };
    let original = trace("source").await.expect("the source stores the trace");
    let copied = trace("fork").await.expect("the copy keeps the trace");
    let drafts = |trace: &[u8]| {
        let trace: serde_json::Value = serde_json::from_slice(trace).unwrap();
        serde_json::json!([
            trace["original"]["data"]["changes"],
            trace["steps"][0]["result"]["data"]["changes"],
        ])
    };
    let drafts = drafts(&copied);
    assert_eq!(copied, original, "the copy keeps the stored trace whole");
    for (name, index) in [("original", 0), ("step", 1)] {
        assert_eq!(
            drafts[index].as_array().map(Vec::len),
            Some(20),
            "the {name} draft keeps its array"
        );
    }
    assert_ne!(drafts[0], drafts[1], "the two drafts differ");
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
