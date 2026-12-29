use super::deletion::Store;
use super::*;
use dim_agent_capabilities::host::{
    ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream,
};
use dim_agent_types::{ModelRequest, TOOL_LIVE_FEATURE, ToolLiveSnapshot, ToolLiveWaiting};

const ASK: &str = r#"tool:ask_user {"questions":[{"header":"Database","question":"Which database?","options":[{"label":"PostgreSQL","description":"managed"},{"label":"SQLite"}]}]}"#;

async fn launch_live(store: &Store) -> RunningServer {
    launch_with(
        Arc::new(MockTools),
        store.config(),
        dim_agent_questions::install,
    )
    .await
    .0
}

fn has_feature(client: &Client, feature: &str) -> bool {
    client
        .features
        .as_array()
        .is_some_and(|features| features.iter().any(|item| item == feature))
}

fn is_tool_live_notice(notice: &Value) -> bool {
    notice["method"] == "session.notice"
        && notice["params"]["source"] == "ToolRegistry"
        && notice["params"]["kind"] == "live"
}

fn parse_live_notice(notice: &Value) -> ToolLiveSnapshot {
    serde_json::from_value(notice["params"]["data"].clone())
        .expect("ToolRegistry/live data decodes as ToolLiveSnapshot")
}

async fn next_live_notice(client: &mut Client) -> ToolLiveSnapshot {
    loop {
        let notice = client.notice("session.notice").await;
        if is_tool_live_notice(&notice) {
            return parse_live_notice(&notice);
        }
    }
}

async fn read_live(client: &mut Client, sid: &str, branch: &str) -> ToolLiveSnapshot {
    let reply = client
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": branch}),
        )
        .await;
    assert_ok(&reply);
    serde_json::from_value(reply["result"].clone())
        .expect("session.tool.live result decodes as ToolLiveSnapshot")
}

fn app_error(reply: &Value) -> &str {
    reply["error"]["data"]["appError"]
        .as_str()
        .unwrap_or_else(|| panic!("expected an error reply: {reply}"))
}

async fn step(client: &mut Client, name: &str) -> Value {
    loop {
        let notice = client.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "step" && event["name"] == name {
            return notice["params"].clone();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_live_questions_respect_opt_in_publication_answer_and_cancel() {
    let store = Store::new();
    let server = launch_live(&store).await;

    let mut opt_in = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut opt_in_b = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut plain = Client::new_version_without_features(&server, false, 4).await;
    let mut v2 = Client::new_version_offering(&server, false, 2, &[TOOL_LIVE_FEATURE]).await;
    let mut restricted = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(server.unix_path.as_ref().unwrap())
                .await
                .unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    let restricted_hello = restricted
        .rpc(
            "hello",
            json!({
                "protocolVersion": 4,
                "clientKind": "other",
                "features": [TOOL_LIVE_FEATURE],
                "submissionAuthorization": {"providerId": "absent", "claims": {}}
            }),
        )
        .await;
    assert_ok(&restricted_hello);
    let restricted_features = restricted_hello["result"]["features"].as_array().unwrap();
    assert!(!restricted_features.contains(&json!(TOOL_LIVE_FEATURE)));

    assert!(has_feature(&opt_in, TOOL_LIVE_FEATURE));
    assert!(!has_feature(&plain, TOOL_LIVE_FEATURE));
    assert!(!has_feature(&v2, TOOL_LIVE_FEATURE));

    let mut params = create(json!(["ask_user"]));
    params["interactive"] = json!(true);
    let created = opt_in.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    for client in [&mut opt_in, &mut opt_in_b, &mut plain] {
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId": sid}))
                .await,
        );
    }

    let opt_in_methods = opt_in
        .rpc("session.methods", json!({"sessionId": sid}))
        .await;
    assert_ok(&opt_in_methods);
    assert!(
        opt_in_methods["result"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|decl| decl["name"] == TOOL_LIVE_FEATURE)
    );
    let plain_methods = plain
        .rpc("session.methods", json!({"sessionId": sid}))
        .await;
    assert_ok(&plain_methods);
    assert!(
        !plain_methods["result"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|decl| decl["name"] == TOOL_LIVE_FEATURE)
    );

    let denied_plain = plain
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_eq!(app_error(&denied_plain), "unknown_method");
    let denied_v2 = v2
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_eq!(app_error(&denied_v2), "unknown_method");
    let denied_restricted = restricted
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_eq!(app_error(&denied_restricted), "unknown_method");

    let missing_branch = opt_in
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": "no-such-branch"}),
        )
        .await;
    assert_eq!(app_error(&missing_branch), "session_invalid_input");

    let initial = read_live(&mut opt_in, &sid, "main").await;
    assert!(initial.revision > 0);
    assert!(initial.waiting.is_empty());
    assert!(initial.batch.is_none());

    let mut held =
        dim_app_server::storage::timeline_testing::hold_publication(&sid, "main", "step/tool-call");
    assert_ok(
        &opt_in
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": ASK}),
            )
            .await,
    );
    settled("question reached publication barrier", held.arrived()).await;
    let before_publish = read_live(&mut opt_in, &sid, "main").await;
    assert_eq!(before_publish, initial);
    assert!(opt_in.notices.iter().all(|n| !is_tool_live_notice(n)));

    held.release();
    let published = next_live_notice(&mut opt_in).await;
    assert!(published.revision > initial.revision);
    assert_eq!(published.branch_id, "main");
    assert!(published.batch.is_none());
    assert_eq!(published.waiting.len(), 1);
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, published);

    let asked = step(&mut plain, "tool-call").await;
    let request_id = asked["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let call_id = asked["event"]["data"]["calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        published.waiting,
        vec![ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: call_id.clone(),
        }]
    );

    let pending_before = plain
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&pending_before);
    let through = pending_before["result"]["through"].as_u64().unwrap();

    let invalid = opt_in_b
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_id,
                "callId": call_id,
                "answers": [{"questionId": "1", "selected": ["NoSuchOption"]}]
            }),
        )
        .await;
    assert_eq!(app_error(&invalid), "invalid_params");
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, published);

    let answered = opt_in_b
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_id,
                "callId": call_id,
                "answers": [{"questionId": "1", "selected": ["SQLite"]}]
            }),
        )
        .await;
    assert_ok(&answered);
    let cleared = next_live_notice(&mut opt_in).await;
    assert!(cleared.revision > published.revision);
    assert!(cleared.waiting.is_empty());
    assert!(cleared.batch.is_none());
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, cleared);

    let duplicate = opt_in_b
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_id,
                "callId": call_id,
                "declined": true
            }),
        )
        .await;
    assert_eq!(app_error(&duplicate), "question_not_pending");
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, cleared);

    assert_ok(
        &opt_in
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    let pending_at_through = plain
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main", "through": through}),
        )
        .await;
    assert_eq!(pending_at_through["result"], pending_before["result"]);
    assert!(
        plain.notices.iter().all(|n| !is_tool_live_notice(n)),
        "non-declaring client must not receive ToolRegistry/live notices"
    );

    assert_ok(
        &opt_in
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": ASK}),
            )
            .await,
    );
    let published_2 = next_live_notice(&mut opt_in).await;
    assert!(published_2.revision > cleared.revision);
    assert_eq!(published_2.waiting.len(), 1);
    assert_ok(
        &opt_in
            .rpc(
                "session.stop",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let cancelled = next_live_notice(&mut opt_in).await;
    assert!(cancelled.revision > published_2.revision);
    assert!(cancelled.waiting.is_empty());
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, cancelled);
    assert_ok(
        &opt_in
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    assert!(plain.notices.iter().all(|n| !is_tool_live_notice(n)));

    server.shutdown();
    server.join().await.unwrap();
}

struct TwoQuestionsModel;

impl ModelDriver for TwoQuestionsModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let first = dim_agent_capabilities::defaults::adapters::EchoModel::last_message(&request)
            .is_some_and(|message| message.role == dim_agent_types::Role::User);
        Box::pin(async move {
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: "two-questions".into(),
            })];
            if !first {
                chunks.push(Ok(ModelChunk::Text("all answered".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id: "two-questions".into(),
                    reason: ModelStopReason::EndTurn,
                }));
                return Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream);
            }
            for (call_id, question) in [("q1", "First question?"), ("q2", "Second question?")] {
                let input = serde_json::from_value(json!({
                    "questions": [{
                        "question": question,
                        "options": [{"label": "Yes"}, {"label": "No"}]
                    }]
                }))
                .unwrap();
                chunks.push(Ok(ModelChunk::ToolStart {
                    id: call_id.into(),
                    name: "ask_user".into(),
                }));
                chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                    id: call_id.into(),
                    name: "ask_user".into(),
                    input,
                })));
            }
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: "two-questions".into(),
                reason: ModelStopReason::ToolUse,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_questions_two_clients_answer_first_removes_only_first_from_waiting() {
    let store = Store::new();
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(Arc::new(TwoQuestionsModel)),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut client_a = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut client_b = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;

    let mut params = create(json!(["ask_user"]));
    params["interactive"] = json!(true);
    let created = client_a.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client_a
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &client_b
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "ask two"}),
            )
            .await,
    );

    let mut both = next_live_notice(&mut client_b).await;
    while both.waiting.len() < 2 {
        both = next_live_notice(&mut client_b).await;
    }
    let request_id = both.waiting[0].request_id.clone();
    assert_eq!(
        both.waiting,
        vec![
            ToolLiveWaiting {
                request_id: request_id.clone(),
                call_id: "q1".into(),
            },
            ToolLiveWaiting {
                request_id: request_id.clone(),
                call_id: "q2".into(),
            },
        ]
    );

    assert_ok(
        &client_a
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "q1",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );
    let after_first = next_live_notice(&mut client_b).await;
    assert!(after_first.revision > both.revision);
    assert_eq!(
        after_first.waiting,
        vec![ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: "q2".into(),
        }]
    );
    assert_eq!(read_live(&mut client_b, &sid, "main").await, after_first);

    assert_ok(
        &client_b
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "q2",
                    "declined": true
                }),
            )
            .await,
    );
    let after_second = next_live_notice(&mut client_b).await;
    assert!(after_second.revision > after_first.revision);
    assert!(after_second.waiting.is_empty());
    assert_ok(
        &client_a
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    server.shutdown();
    server.join().await.unwrap();
}
