use super::deletion::Store;
use super::*;
use dim_agent_capabilities::hooks::{
    CallbackHookEvent, HookCallbackDecision, HookCallbackRegistration, HookCallbackReply,
    HookSourceId, HookSourceSnapshot, HookSourceState, HookSources, HookSourcesSnapshot, OnFailure,
    ReadHookSources,
};
use dim_agent_capabilities::host::{
    ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream, ToolConcurrency,
};
use dim_agent_capabilities::host_platform::{HostFacts, HostPlatform, ShellStatus};
use dim_agent_types::{
    ModelRequest, TOOL_LIVE_FEATURE, TOOL_LIVE_NOTICE_KIND, TOOL_LIVE_NOTICE_SOURCE, ToolLiveCall,
    ToolLivePhase, ToolLiveSnapshot, ToolLiveWaiting,
};
use tokio::sync::Notify;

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

struct CaptureToolLive {
    live: rutis::host::Key<dim_agent_capabilities::tool_registry::live::ToolLive>,
    slot: Arc<std::sync::Mutex<Option<Arc<dim_agent_capabilities::tool_registry::live::ToolLive>>>>,
}

impl rutis::host::DynPlugin for CaptureToolLive {
    fn name(&self) -> &str {
        "CaptureToolLive"
    }

    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.live.erase()]
    }

    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            *self.slot.lock().unwrap() = Some(ctx.require_at(&self.live)?);
            Ok(rutis::host::Effect::Done)
        })
    }
}

fn install_capture_tool_live(
    builder: &mut dim_agent_runtime::AgentBuilder,
    slot: Arc<std::sync::Mutex<Option<Arc<dim_agent_capabilities::tool_registry::live::ToolLive>>>>,
) {
    builder.require_feature(dim_agent_runtime::Feature::new("CaptureToolLive").session(
        "CaptureToolLive",
        move |names| {
            Ok(Box::new(CaptureToolLive {
                live: names.key()?,
                slot: slot.clone(),
            }))
        },
    ));
}

fn has_feature(client: &Client, feature: &str) -> bool {
    client
        .features
        .as_array()
        .is_some_and(|features| features.iter().any(|item| item == feature))
}

fn is_tool_live_notice(notice: &Value) -> bool {
    notice["method"] == "session.notice"
        && notice["params"]["source"] == TOOL_LIVE_NOTICE_SOURCE
        && notice["params"]["kind"] == TOOL_LIVE_NOTICE_KIND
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

async fn next_live_notice_newer(client: &mut Client, min_revision: u64) -> ToolLiveSnapshot {
    loop {
        let snap = next_live_notice(client).await;
        if snap.revision > min_revision {
            return snap;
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
async fn hello_omits_tool_live_when_only_tool_methods_are_installed() {
    let store = Store::new();
    let mut parts = None;
    let (server, _) = launch_with(Arc::new(MockTools), store.config(), |builder| {
        builder
            .feature(Feature::new("ToolLive"))
            .exclude_part("ToolLive");
        parts = Some(builder.parts());
    })
    .await;
    let parts = parts.unwrap();
    let session = dim_agent_runtime::PartScope::Session;
    assert!(dim_agent_runtime::has_part(&parts, session, "ToolMethods"));
    assert!(!dim_agent_runtime::has_part(&parts, session, "ToolLive"));
    let client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    assert!(!has_feature(&client, TOOL_LIVE_FEATURE));
    server.shutdown();
    server.join().await.unwrap();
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

    let mut params = create(json!(["ask_user", "branch"]));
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

    let mut params = create(json!(["ask_user", "branch"]));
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
    while both.waiting.len() < 2 || both.batch.is_none() {
        both = next_live_notice_newer(&mut client_b, both.revision).await;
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
    assert_eq!(
        both.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "q1".into(),
                phase: ToolLivePhase::Pending,
            },
            ToolLiveCall {
                call_id: "q2".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    let pending_pair = client_b
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&pending_pair);
    let pair_through = pending_pair["result"]["through"].as_u64().unwrap();
    assert_eq!(
        pending_pair["result"]["batches"][0]["calls"]
            .as_array()
            .unwrap()
            .len(),
        2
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
    let mut observed = Vec::new();
    let mut last = both.clone();
    loop {
        let next = next_live_notice_newer(&mut client_b, last.revision).await;
        assert!(next.revision > last.revision);
        if let Some(batch) = &next.batch {
            assert!(
                batch
                    .calls
                    .iter()
                    .all(|call| call.phase != ToolLivePhase::Active),
                "ask_user must never become active: {next:?}"
            );
        }
        observed.push(next.clone());
        last = next;
        if last.waiting.len() == 1
            && last
                .batch
                .as_ref()
                .is_some_and(|batch| batch.calls[0].phase == ToolLivePhase::Ended)
        {
            break;
        }
    }
    assert_eq!(
        observed[0].waiting,
        vec![ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: "q2".into(),
        }]
    );
    assert_eq!(
        last.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "q1".into(),
                phase: ToolLivePhase::Ended,
            },
            ToolLiveCall {
                call_id: "q2".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    assert_eq!(read_live(&mut client_b, &sid, "main").await, last);
    let pending_after_first = client_b
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main", "through": pair_through}),
        )
        .await;
    assert_eq!(pending_after_first["result"], pending_pair["result"]);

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
    let mut final_snap = last;
    while !final_snap.waiting.is_empty() || final_snap.batch.is_some() {
        let next = next_live_notice(&mut client_b).await;
        assert!(next.revision > final_snap.revision);
        if let Some(batch) = &next.batch {
            assert!(
                batch
                    .calls
                    .iter()
                    .all(|call| call.phase != ToolLivePhase::Active),
                "ask_user must never become active: {next:?}"
            );
        }
        final_snap = next;
    }
    assert_eq!(read_live(&mut client_b, &sid, "main").await, final_snap);
    assert_ok(
        &client_a
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let pending_after_settlement = client_b
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main", "through": pair_through}),
        )
        .await;
    assert_eq!(pending_after_settlement["result"], pending_pair["result"]);
    let pending_at_head = client_b
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_eq!(pending_at_head["result"]["batches"], json!([]));

    server.shutdown();
    server.join().await.unwrap();
}

struct ScriptedBatchModel {
    calls: Vec<ToolCall>,
    requests: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
}

impl ScriptedBatchModel {
    fn new(calls: Vec<ToolCall>) -> Self {
        Self {
            calls,
            requests: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl ModelDriver for ScriptedBatchModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.requests.lock().unwrap().push(request.clone());
        let first = dim_agent_capabilities::defaults::adapters::EchoModel::last_message(&request)
            .is_some_and(|message| message.role == dim_agent_types::Role::User);
        let calls = if first {
            self.calls.clone()
        } else {
            Vec::new()
        };
        Box::pin(async move {
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: "scripted".into(),
            })];
            if calls.is_empty() {
                chunks.push(Ok(ModelChunk::Text("done".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id: "scripted".into(),
                    reason: ModelStopReason::EndTurn,
                }));
                return Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream);
            }
            for call in calls {
                chunks.push(Ok(ModelChunk::ToolStart {
                    id: call.id.clone(),
                    name: call.name.clone(),
                }));
                chunks.push(Ok(ModelChunk::ToolUse(call)));
            }
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: "scripted".into(),
                reason: ModelStopReason::ToolUse,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct BlockingReadTool {
    entered: Notify,
    release: Notify,
}

impl ToolDriver for BlockingReadTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut def = dim_agent_capabilities::tool_registry::definition(
            "slow_read",
            "Blocking concurrent read",
            json!({"type": "object"}),
        );
        def.risk = Some("read".into());
        vec![def]
    }

    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        ToolConcurrency::Concurrent
    }

    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            self.entered.notify_one();
            tokio::select! {
                _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                _ = self.release.notified() => Ok(ToolResult::text("read output")),
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_read_and_question_batch_reports_read_ended_before_batch_result() {
    let store = Store::new();
    let read_tool = Arc::new(BlockingReadTool {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let question_input = serde_json::from_value(json!({
        "questions": [{
            "question": "Continue?",
            "options": [{"label": "Yes"}, {"label": "No"}]
        }]
    }))
    .unwrap();
    let model = Arc::new(ScriptedBatchModel::new(vec![
        ToolCall {
            id: "read-1".into(),
            name: "slow_read".into(),
            input: Default::default(),
        },
        ToolCall {
            id: "question-1".into(),
            name: "ask_user".into(),
            input: question_input,
        },
    ]));
    let server = launch_inner_with_model(
        read_tool.clone(),
        Some(model.clone()),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut opt_in = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut plain = Client::new_version_without_features(&server, false, 4).await;

    let created = opt_in
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "interactive": true,
                "tools": ["slow_read", "ask_user"],
                "permissionPolicy": {"allowedTools": ["slow_read", "ask_user"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &opt_in
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(&plain.rpc("session.attach", json!({"sessionId": sid})).await);

    assert_ok(
        &opt_in
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );

    settled("slow_read entered execution", read_tool.entered.notified()).await;
    let mut running = next_live_notice(&mut opt_in).await;
    while running.waiting.is_empty() || running.batch.is_none() {
        running = next_live_notice_newer(&mut opt_in, running.revision).await;
    }
    let request_id = running.waiting[0].request_id.clone();
    let call_event_id = running.batch.as_ref().unwrap().call_event_id.clone();
    assert_eq!(
        running.waiting,
        vec![ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: "question-1".into(),
        }]
    );
    assert_eq!(
        running.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "read-1".into(),
                phase: ToolLivePhase::Active,
            },
            ToolLiveCall {
                call_id: "question-1".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    assert_eq!(read_live(&mut opt_in, &sid, "main").await, running);

    read_tool.release.notify_one();
    let read_done = next_live_notice_newer(&mut opt_in, running.revision).await;
    assert!(read_done.revision > running.revision);
    assert_eq!(read_done.waiting, running.waiting);
    let batch = read_done.batch.as_ref().expect("batch remains open");
    assert_eq!(batch.request_id, request_id);
    assert_eq!(batch.call_event_id, call_event_id);
    assert_eq!(
        batch.calls,
        vec![
            ToolLiveCall {
                call_id: "read-1".into(),
                phase: ToolLivePhase::Ended,
            },
            ToolLiveCall {
                call_id: "question-1".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    assert!(
        opt_in.notices.iter().all(|n| {
            !(n["method"] == "session.event" && n["params"]["event"]["name"] == "tool-result")
        }),
        "read became ended before the batch result was emitted"
    );

    assert_ok(
        &opt_in
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "question-1",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );
    let mut cleared = read_done;
    while !cleared.waiting.is_empty() || cleared.batch.is_some() {
        let next = next_live_notice(&mut opt_in).await;
        assert!(next.revision > cleared.revision);
        cleared = next;
    }
    let result_event = step(&mut plain, "tool-result").await;
    let results = result_event["event"]["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["call_id"], "read-1");
    assert_eq!(results[1]["call_id"], "question-1");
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

struct SegmentedApprovalTools {
    prepare_a_entered: Notify,
    prepare_a_release: Notify,
    run_b_entered: Notify,
    run_b_release: Notify,
    run_c_entered: Notify,
    run_c_release: Notify,
}

impl ToolDriver for SegmentedApprovalTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut write_a = dim_agent_capabilities::tool_registry::definition(
            "write_a",
            "First exclusive write",
            json!({"type": "object"}),
        );
        write_a.risk = Some("write_filesystem".into());
        let mut write_b = dim_agent_capabilities::tool_registry::definition(
            "write_b",
            "Second exclusive write",
            json!({"type": "object"}),
        );
        write_b.risk = Some("write_filesystem".into());
        let mut read_c = dim_agent_capabilities::tool_registry::definition(
            "read_c",
            "Trailing concurrent read",
            json!({"type": "object"}),
        );
        read_c.risk = Some("read".into());
        vec![write_a, write_b, read_c]
    }

    fn resolve_write(&self, call: ToolCall, cancel: CancellationToken) -> HostFuture<'_, ToolCall> {
        Box::pin(async move {
            if call.name == "write_a" {
                self.prepare_a_entered.notify_one();
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = self.prepare_a_release.notified() => {}
                }
            }
            Ok(call)
        })
    }

    fn concurrency(&self, call: &ToolCall) -> ToolConcurrency {
        if call.name == "read_c" {
            ToolConcurrency::Concurrent
        } else {
            ToolConcurrency::Exclusive
        }
    }

    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            match call.name.as_str() {
                "write_b" => {
                    self.run_b_entered.notify_one();
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                        _ = self.run_b_release.notified() => Ok(ToolResult::text("b ok")),
                    }
                }
                "read_c" => {
                    self.run_c_entered.notify_one();
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                        _ = self.run_c_release.notified() => Ok(ToolResult::text("c ok")),
                    }
                }
                _ => Ok(ToolResult::text("ok")),
            }
        })
    }
}

async fn next_approval_request(client: &mut Client) -> Value {
    client.notice("approval.request").await["params"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segmented_batch_approvals_transition_active_to_pending_and_merge_handover() {
    let store = Store::new();
    let workspace = temp_dir("tool-live-ws-");
    let outside = temp_dir("tool-live-outside-");
    let outside_a = outside.path().join("a.txt").to_string_lossy().into_owned();
    let outside_b = outside.path().join("b.txt").to_string_lossy().into_owned();
    let tools = Arc::new(SegmentedApprovalTools {
        prepare_a_entered: Notify::new(),
        prepare_a_release: Notify::new(),
        run_b_entered: Notify::new(),
        run_b_release: Notify::new(),
        run_c_entered: Notify::new(),
        run_c_release: Notify::new(),
    });
    let model = Arc::new(ScriptedBatchModel::new(vec![
        ToolCall {
            id: "a".into(),
            name: "write_a".into(),
            input: serde_json::from_value(json!({"path": outside_a})).unwrap(),
        },
        ToolCall {
            id: "b".into(),
            name: "write_b".into(),
            input: serde_json::from_value(json!({"path": outside_b})).unwrap(),
        },
        ToolCall {
            id: "c".into(),
            name: "read_c".into(),
            input: Default::default(),
        },
    ]));
    let captured_live = Arc::new(std::sync::Mutex::new(None));
    let capture_slot = captured_live.clone();
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model),
        store.config(),
        move |builder| {
            dim_app_server::collaboration::install(builder);
            install_capture_tool_live(builder, capture_slot.clone());
        },
        |_| {},
    )
    .await
    .unwrap();

    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": workspace.path(),
                "interactive": true,
                "tools": ["write_a", "write_b", "read_c"],
                "permissionPolicy": {"preset": "workspace-write", "allowedTools": ["read_c"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );

    settled(
        "write_a entered write preparation",
        tools.prepare_a_entered.notified(),
    )
    .await;
    let preparing = next_live_notice(&mut client).await;
    let phases = |snap: &ToolLiveSnapshot| -> Vec<ToolLivePhase> {
        snap.batch
            .as_ref()
            .unwrap()
            .calls
            .iter()
            .map(|c| c.phase)
            .collect()
    };
    assert_eq!(
        phases(&preparing),
        vec![
            ToolLivePhase::Active,
            ToolLivePhase::Pending,
            ToolLivePhase::Pending,
        ]
    );

    let approval_b = next_approval_request(&mut client).await;
    assert_eq!(approval_b["call"]["name"], "write_b");
    let approval_b_id = approval_b["requestId"].as_str().unwrap().to_owned();

    tools.prepare_a_release.notify_one();
    let approval_a = next_approval_request(&mut client).await;
    assert_eq!(approval_a["call"]["name"], "write_a");
    let approval_a_id = approval_a["requestId"].as_str().unwrap().to_owned();

    let blocked = next_live_notice(&mut client).await;
    assert!(blocked.revision > preparing.revision);
    assert_eq!(
        phases(&blocked),
        vec![
            ToolLivePhase::Pending,
            ToolLivePhase::Pending,
            ToolLivePhase::Pending,
        ]
    );

    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": approval_b_id,
                    "decision": "allow"
                }),
            )
            .await,
    );
    let live = captured_live.lock().unwrap().clone().unwrap();
    settled("write_b finished post-approval recheck", async {
        while live.is_call_waiting_approval("main", "b") {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(
        read_live(&mut client, &sid, "main").await,
        blocked,
        "approving a call in a later segment keeps it pending with no revision bump"
    );

    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": approval_a_id,
                    "decision": "deny"
                }),
            )
            .await,
    );
    settled("write_b started executing", tools.run_b_entered.notified()).await;
    let handed_to_b = next_live_notice(&mut client).await;
    assert!(handed_to_b.revision > blocked.revision);
    assert_eq!(
        phases(&handed_to_b),
        vec![
            ToolLivePhase::Ended,
            ToolLivePhase::Active,
            ToolLivePhase::Pending,
        ],
        "denying segment 0 merges ended + next-segment activation without flashing a active"
    );

    tools.run_b_release.notify_one();
    settled("read_c started executing", tools.run_c_entered.notified()).await;
    let handed_to_c = next_live_notice(&mut client).await;
    assert!(handed_to_c.revision > handed_to_b.revision);
    assert_eq!(
        phases(&handed_to_c),
        vec![
            ToolLivePhase::Ended,
            ToolLivePhase::Ended,
            ToolLivePhase::Active,
        ]
    );

    tools.run_c_release.notify_one();
    let done = next_live_notice(&mut client).await;
    assert!(done.revision > handed_to_c.revision);
    assert!(done.batch.is_none());
    assert!(done.waiting.is_empty());
    assert_eq!(read_live(&mut client, &sid, "main").await, done);

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_end_and_reload_clean_state_and_keep_revisions_monotonic() {
    let store = Store::new();
    let config = store.config();
    let server = launch_with(
        Arc::new(MockTools),
        config.clone(),
        dim_agent_questions::install,
    )
    .await
    .0;

    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user", "branch"]));
    params["interactive"] = json!(true);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let main_initial = read_live(&mut client, &sid, "main").await;
    let head = client
        .rpc(
            "session.history",
            json!({"sessionId": sid, "branchId": "main", "after": 0, "limit": 16}),
        )
        .await["result"]["through"]
        .as_u64()
        .unwrap();
    let child_created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": sid, "parentBranchId": "main", "at": head, "prompt": ASK}),
        )
        .await;
    assert_ok(&child_created);
    let child = child_created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut child_waiting = next_live_notice(&mut client).await;
    while child_waiting.branch_id != child || child_waiting.waiting.is_empty() {
        child_waiting = next_live_notice(&mut client).await;
    }
    assert!(child_waiting.revision > main_initial.revision);
    assert_eq!(read_live(&mut client, &sid, &child).await, child_waiting);

    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": sid, "branchId": child}),
            )
            .await,
    );
    let mut child_cleared = next_live_notice(&mut client).await;
    while child_cleared.branch_id != child || !child_cleared.waiting.is_empty() {
        child_cleared = next_live_notice(&mut client).await;
    }
    assert!(child_cleared.revision > child_waiting.revision);
    assert!(child_cleared.batch.is_none());
    assert_eq!(read_live(&mut client, &sid, &child).await, child_cleared);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (restarted, agent) =
        launch_with(Arc::new(MockTools), config, dim_agent_questions::install).await;
    assert!(agent.get_session(&sid).is_none());
    let mut reader = Client::new_version_offering(&restarted, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let restored = read_live(&mut reader, &sid, "main").await;
    assert!(
        restored.revision > child_cleared.revision,
        "a fresh ToolRegistry generation in the same server process mints a larger revision even when empty"
    );
    assert!(restored.waiting.is_empty());
    assert!(restored.batch.is_none());

    drop(reader);
    drop(agent);
    restarted.shutdown();
    restarted.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_buffering_coalesces_live_notices_and_read_waits_for_initial_replay() {
    let store = Store::new();
    let server = launch_live(&store).await;

    let mut driver = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user", "branch"]));
    params["interactive"] = json!(true);
    let created = driver.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &driver
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let mut observer = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let publish_hold = server.hold_next_attach_publish().unwrap();
    let attach_req = observer
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    settled(
        "observer attach entered publish hold",
        publish_hold.entered.notified(),
    )
    .await;

    assert_ok(
        &driver
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": ASK}),
            )
            .await,
    );
    let published = next_live_notice(&mut driver).await;
    assert_eq!(published.waiting.len(), 1);
    let waiting = &published.waiting[0];
    assert_ok(
        &driver
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": waiting.request_id,
                    "callId": waiting.call_id,
                    "answers": [{"questionId": "1", "selected": ["SQLite"]}]
                }),
            )
            .await,
    );
    let cleared = next_live_notice(&mut driver).await;
    assert!(cleared.revision > published.revision);
    assert!(cleared.waiting.is_empty());
    assert_ok(
        &driver
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    publish_hold.release.notify_one();
    let attach_reply = observer.response(attach_req).await;
    assert_ok(&attach_reply);
    let live_after_coalesce = next_live_notice(&mut observer).await;
    assert_eq!(
        live_after_coalesce, cleared,
        "buffering coalesces multiple live notices on the same branch to the highest revision"
    );
    let remaining_live: Vec<_> = observer
        .notices
        .iter()
        .filter(|n| is_tool_live_notice(n))
        .collect();
    assert!(remaining_live.is_empty());

    let mut replayer = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let replay_hold = server.hold_next_attach_replay().unwrap();
    let attach_reply = replayer
        .rpc("session.attach", json!({"sessionId": sid}))
        .await;
    assert_ok(&attach_reply);
    settled(
        "replayer attach entered post-reply replay hold",
        replay_hold.entered.notified(),
    )
    .await;

    assert_ok(
        &driver
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": ASK}),
            )
            .await,
    );
    let waiting_2 = next_live_notice(&mut driver).await;
    assert_eq!(waiting_2.waiting.len(), 1);

    let read_req = replayer
        .send(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    replay_hold.release.notify_one();
    let read_reply = replayer.response(read_req).await;
    assert_ok(&read_reply);
    let read_snap: ToolLiveSnapshot = serde_json::from_value(read_reply["result"].clone()).unwrap();
    let noticed_2 = next_live_notice(&mut replayer).await;
    let best = if read_snap.revision >= noticed_2.revision {
        read_snap
    } else {
        noticed_2
    };
    assert_eq!(best, waiting_2);

    assert_ok(
        &driver
            .rpc(
                "session.stop",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    assert_ok(
        &driver
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_live_observer_coalesces_snapshots_without_disconnecting() {
    let store = Store::new();
    let calls = (0..360)
        .map(|i| ToolCall {
            id: format!("call_{i:03}"),
            name: "echo".into(),
            input: serde_json::from_value(json!({"text": "ok"})).unwrap(),
        })
        .collect();
    let model = Arc::new(ScriptedBatchModel::new(calls));
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(model.clone()),
        store.config(),
        dim_app_server::collaboration::install,
        |_| {},
    )
    .await
    .unwrap();
    let mut driver = Client::new_version_without_features(&server, false, 4).await;
    let mut slow = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut plain = Client::new_version_without_features(&server, false, 4).await;
    let created = driver.rpc("session.create", create(json!(["echo"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    for client in [&mut slow, &mut plain, &mut driver] {
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId": sid}))
                .await,
        );
    }
    assert_ok(
        &driver
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );
    assert_ok(
        &driver
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let result = step(&mut driver, "tool-result").await;
    assert_eq!(
        result["event"]["data"]["results"].as_array().unwrap().len(),
        360
    );
    assert_eq!(model.requests.lock().unwrap().len(), 2);

    let try_ping = |mut client: Client| async move {
        let Transport::Unix(stream) = &mut client.transport else {
            unreachable!()
        };
        let req = b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"daemon.ping\",\"params\":{}}\n";
        stream.get_mut().write_all(req).await?;
        let mut live_snapshots = Vec::new();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 {
                return Err(std::io::Error::other("unexpected EOF before ping reply"));
            }
            let item: Value = serde_json::from_str(&line).unwrap();
            if is_tool_live_notice(&item) {
                live_snapshots.push(parse_live_notice(&item));
            }
            if item["id"] == 99 {
                return Ok((client, live_snapshots));
            }
        }
    };
    let plain_result = settled("plain client answered ping", try_ping(plain)).await;
    let live_result = settled("slow live observer answered ping", try_ping(slow)).await;
    assert!(
        plain_result.is_ok(),
        "plain client failed: {:?}",
        plain_result.err()
    );
    let (mut slow, mut live_snapshots) =
        live_result.expect("slow live observer must not disconnect");
    settled("slow observer received the final live snapshot", async {
        while live_snapshots
            .last()
            .is_none_or(|snapshot| snapshot.batch.is_some() || !snapshot.waiting.is_empty())
        {
            live_snapshots.push(next_live_notice(&mut slow).await);
        }
    })
    .await;
    for pair in live_snapshots.windows(2) {
        assert!(
            pair[1].revision > pair[0].revision,
            "live observer revisions must strictly increase"
        );
    }
    let settled_live = read_live(&mut slow, &sid, "main").await;
    assert_eq!(live_snapshots.last(), Some(&settled_live));
    assert!(settled_live.batch.is_none());
    assert!(settled_live.waiting.is_empty());

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_question_survives_tool_binding_reload() {
    let store = Store::new();
    let server = launch_live(&store).await;
    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user"]));
    params["interactive"] = json!(true);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let questions = session
        .session_service::<dim_agent_questions::Questions>()
        .unwrap();
    let q = questions.clone();
    let answer = tokio::spawn(async move {
        q.ask_interactive(
            serde_json::from_value(json!({
                "branchId": "main",
                "requestId": "r1",
                "callId": "q1",
                "questions": [{
                    "question": "Proceed?",
                    "options": [{"label": "Yes"}, {"label": "No"}]
                }]
            }))
            .unwrap(),
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
    });
    let first = settled(
        "interactive question entered live waiting",
        next_live_notice(&mut client),
    )
    .await;
    assert_eq!(first.waiting.len(), 1);

    let binding = session
        .branch_diagnostics("main")
        .unwrap()
        .plugins
        .into_iter()
        .find(|p| p.name == "ToolBinding")
        .unwrap()
        .id;
    server
        .root()
        .view(binding)
        .unwrap()
        .restart()
        .await
        .unwrap();
    let after = read_live(&mut client, &sid, "main").await;
    assert_eq!(after.waiting, first.waiting);

    let reply = client
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": "r1",
                "callId": "q1",
                "declined": true
            }),
        )
        .await;
    assert_ok(&reply);
    assert!(answer.await.unwrap().unwrap().declined);
    let cleared = next_live_notice_newer(&mut client, after.revision).await;
    assert!(cleared.waiting.is_empty());

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn questions_plugin_unload_clears_waiting_before_waking_waiter() {
    let store = Store::new();
    let captured_live = Arc::new(std::sync::Mutex::new(None));
    let capture_slot = captured_live.clone();
    let server = launch_with(Arc::new(MockTools), store.config(), move |builder| {
        dim_agent_questions::install(builder);
        install_capture_tool_live(builder, capture_slot.clone());
    })
    .await
    .0;
    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user"]));
    params["interactive"] = json!(true);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let live = captured_live.lock().unwrap().clone().unwrap();
    let questions = session
        .session_service::<dim_agent_questions::Questions>()
        .unwrap();
    let q = questions.clone();
    let live_for_waiter = live.clone();
    let answer = tokio::spawn(async move {
        let outcome = q
            .ask_interactive(
                serde_json::from_value(json!({
                    "branchId": "main",
                    "requestId": "r-unload",
                    "callId": "q-unload",
                    "questions": [{
                        "question": "Proceed?",
                        "options": [{"label": "Yes"}, {"label": "No"}]
                    }]
                }))
                .unwrap(),
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await;
        let snapshot_on_wake = live_for_waiter.try_snapshot("main").unwrap();
        (outcome, snapshot_on_wake)
    });
    let first = next_live_notice(&mut client).await;
    assert_eq!(first.waiting.len(), 1);

    let questions_plugin = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|p| p.name == "Questions")
        .unwrap()
        .id;
    server
        .root()
        .view(questions_plugin)
        .unwrap()
        .restart()
        .await
        .unwrap();
    let (outcome, snapshot_on_wake) = answer.await.unwrap();
    assert!(matches!(
        outcome,
        Err(dim_agent_questions::AskQuestionsError::Closed { .. })
    ));
    assert!(
        snapshot_on_wake.waiting.is_empty(),
        "live waiting must be cleared before waiter is woken on plugin unload: {snapshot_on_wake:?}"
    );
    let cleared = next_live_notice_newer(&mut client, first.revision).await;
    assert!(cleared.waiting.is_empty());

    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn delayed_approval_recheck_keeps_next_segment_pending_without_flashing_denied_call() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let store = Store::new();
            let workspace = temp_dir("tool-live-ws-");
            let outside = temp_dir("tool-live-outside-");
            let outside_a = outside.path().join("a.txt").to_string_lossy().into_owned();
            let outside_b = outside.path().join("b.txt").to_string_lossy().into_owned();
            let tools = Arc::new(SegmentedApprovalTools {
                prepare_a_entered: Notify::new(),
                prepare_a_release: Notify::new(),
                run_b_entered: Notify::new(),
                run_b_release: Notify::new(),
                run_c_entered: Notify::new(),
                run_c_release: Notify::new(),
            });
            let model = Arc::new(ScriptedBatchModel::new(vec![
                ToolCall {
                    id: "a".into(),
                    name: "write_a".into(),
                    input: serde_json::from_value(json!({"path": outside_a})).unwrap(),
                },
                ToolCall {
                    id: "b".into(),
                    name: "write_b".into(),
                    input: serde_json::from_value(json!({"path": outside_b})).unwrap(),
                },
                ToolCall {
                    id: "c".into(),
                    name: "read_c".into(),
                    input: Default::default(),
                },
            ]));
            let server = launch_inner_with_model(
                tools.clone(),
                Some(model),
                store.config(),
                dim_app_server::collaboration::install,
                |_| {},
            )
            .await
            .unwrap();

            let mut client =
                Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
            let created = client
                .rpc(
                    "session.create",
                    json!({
                        "cwd": workspace.path(),
                        "interactive": true,
                        "tools": ["write_a", "write_b", "read_c"],
                        "permissionPolicy": {
                            "preset": "workspace-write",
                            "allowedTools": ["read_c"]
                        }
                    }),
                )
                .await;
            assert_ok(&created);
            let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
            assert_ok(
                &client
                    .rpc("session.attach", json!({"sessionId": sid}))
                    .await,
            );
            assert_ok(
                &client
                    .rpc(
                        "session.submit",
                        json!({"sessionId": sid, "branchId": "main", "text": "go"}),
                    )
                    .await,
            );

            settled(
                "write_a entered write preparation",
                tools.prepare_a_entered.notified(),
            )
            .await;
            let preparing = next_live_notice(&mut client).await;
            let phases = |snap: &ToolLiveSnapshot| -> Vec<ToolLivePhase> {
                snap.batch
                    .as_ref()
                    .unwrap()
                    .calls
                    .iter()
                    .map(|c| c.phase)
                    .collect()
            };
            assert_eq!(
                phases(&preparing),
                vec![
                    ToolLivePhase::Active,
                    ToolLivePhase::Pending,
                    ToolLivePhase::Pending,
                ]
            );

            let approval_b = next_approval_request(&mut client).await;
            assert_eq!(approval_b["call"]["name"], "write_b");
            let approval_b_id = approval_b["requestId"].as_str().unwrap().to_owned();

            tools.prepare_a_release.notify_one();
            let approval_a = next_approval_request(&mut client).await;
            assert_eq!(approval_a["call"]["name"], "write_a");
            let approval_a_id = approval_a["requestId"].as_str().unwrap().to_owned();

            let blocked = next_live_notice_newer(&mut client, preparing.revision).await;
            assert_eq!(
                phases(&blocked),
                vec![
                    ToolLivePhase::Pending,
                    ToolLivePhase::Pending,
                    ToolLivePhase::Pending,
                ]
            );

            let (release, held) = std::sync::mpsc::channel::<()>();
            let (entered, ready) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                held.recv_timeout(FLOW_GUARD).is_ok()
            });
            ready.await.unwrap();

            assert_ok(
                &client
                    .rpc(
                        "approval.respond",
                        json!({
                            "sessionId": sid,
                            "branchId": "main",
                            "requestId": approval_b_id,
                            "decision": "allow"
                        }),
                    )
                    .await,
            );
            assert_eq!(
                read_live(&mut client, &sid, "main").await,
                blocked,
                "approving a call in a later segment keeps it pending with no revision bump"
            );

            assert_ok(
                &client
                    .rpc(
                        "approval.respond",
                        json!({
                            "sessionId": sid,
                            "branchId": "main",
                            "requestId": approval_a_id,
                            "decision": "deny"
                        }),
                    )
                    .await,
            );
            let a_ended_b_rechecking = next_live_notice_newer(&mut client, blocked.revision).await;
            assert_eq!(
                phases(&a_ended_b_rechecking),
                vec![
                    ToolLivePhase::Ended,
                    ToolLivePhase::Pending,
                    ToolLivePhase::Pending,
                ],
                "denying a never flashes a active while b is still rechecking"
            );

            let _ = release.send(());
            assert!(worker.await.unwrap());
            settled("write_b started executing", tools.run_b_entered.notified()).await;
            let handed_to_b =
                next_live_notice_newer(&mut client, a_ended_b_rechecking.revision).await;
            assert_eq!(
                phases(&handed_to_b),
                vec![
                    ToolLivePhase::Ended,
                    ToolLivePhase::Active,
                    ToolLivePhase::Pending,
                ]
            );

            tools.run_b_release.notify_one();
            settled("read_c started executing", tools.run_c_entered.notified()).await;
            let handed_to_c = next_live_notice_newer(&mut client, handed_to_b.revision).await;
            assert_eq!(
                phases(&handed_to_c),
                vec![
                    ToolLivePhase::Ended,
                    ToolLivePhase::Ended,
                    ToolLivePhase::Active,
                ]
            );

            tools.run_c_release.notify_one();
            let done = next_live_notice_newer(&mut client, handed_to_c.revision).await;
            assert!(done.batch.is_none());
            assert!(done.waiting.is_empty());
            assert_eq!(read_live(&mut client, &sid, "main").await, done);

            assert_ok(
                &client
                    .rpc(
                        "session.idle",
                        json!({"sessionId": sid, "branchId": "main"}),
                    )
                    .await,
            );
            server.shutdown();
            server.join().await.unwrap();
        });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_live_reload_settles_current_turn_and_tracks_next_turn_live() {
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
    let mut plain = Client::new_version_without_features(&server, false, 4).await;
    let mut live = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user", "branch"]));
    params["interactive"] = json!(true);
    let created = plain.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    for client in [&mut live, &mut plain] {
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId": sid}))
                .await,
        );
    }
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let questions = session
        .session_service::<dim_agent_questions::Questions>()
        .unwrap();

    assert_ok(
        &plain
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "ask two"}),
            )
            .await,
    );
    settled("turn 1 tool-call published", step(&mut plain, "tool-call")).await;
    settled("turn 1 questions registered", async {
        while questions.pending_summary().count != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut before = next_live_notice(&mut live).await;
    while before.waiting.len() < 2 || before.batch.is_none() {
        before = next_live_notice_newer(&mut live, before.revision).await;
    }

    let tool_live_id = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|p| p.name == "ToolLive")
        .unwrap()
        .id;
    server
        .root()
        .view(tool_live_id)
        .unwrap()
        .restart()
        .await
        .unwrap();
    assert_ok(
        &plain
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let after_restart = read_live(&mut live, &sid, "main").await;
    assert!(after_restart.revision > before.revision);
    assert!(after_restart.waiting.is_empty());
    assert!(after_restart.batch.is_none());

    let mut fresh = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    assert_ok(&fresh.rpc("session.attach", json!({"sessionId": sid})).await);

    assert_ok(
        &plain
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "ask two again"}),
            )
            .await,
    );
    let turn2_call = settled("turn 2 tool-call published", step(&mut plain, "tool-call")).await;
    let request_id = turn2_call["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut turn2_live = next_live_notice_newer(&mut live, after_restart.revision).await;
    while turn2_live.waiting.len() < 2 || turn2_live.batch.is_none() {
        turn2_live = next_live_notice_newer(&mut live, turn2_live.revision).await;
    }
    let mut turn2_fresh = next_live_notice(&mut fresh).await;
    while turn2_fresh.waiting.len() < 2 || turn2_fresh.batch.is_none() {
        turn2_fresh = next_live_notice_newer(&mut fresh, turn2_fresh.revision).await;
    }
    assert_eq!(turn2_live.waiting.len(), 2);
    assert!(turn2_live.batch.is_some());
    assert_eq!(read_live(&mut live, &sid, "main").await, turn2_live);
    assert_eq!(read_live(&mut fresh, &sid, "main").await, turn2_live);
    assert_eq!(turn2_fresh, turn2_live);

    for call in ["q1", "q2"] {
        assert_ok(
            &plain
                .rpc(
                    "session.question.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "callId": call,
                        "declined": true
                    }),
                )
                .await,
        );
    }
    assert_ok(
        &plain
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let mut live_done = next_live_notice_newer(&mut live, turn2_live.revision).await;
    while !live_done.waiting.is_empty() || live_done.batch.is_some() {
        live_done = next_live_notice_newer(&mut live, live_done.revision).await;
    }
    let mut fresh_done = next_live_notice_newer(&mut fresh, turn2_fresh.revision).await;
    while !fresh_done.waiting.is_empty() || fresh_done.batch.is_some() {
        fresh_done = next_live_notice_newer(&mut fresh, fresh_done.revision).await;
    }
    assert_eq!(read_live(&mut live, &sid, "main").await, live_done);
    assert_eq!(read_live(&mut fresh, &sid, "main").await, fresh_done);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_live_snapshot_is_skipped_without_stalling_subsequent_notices() {
    let store = Store::new();
    let server = launch_live(&store).await;
    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut params = create(json!(["ask_user"]));
    params["interactive"] = json!(true);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let questions = session
        .session_service::<dim_agent_questions::Questions>()
        .unwrap();
    let register = |branch: &str, call: &str| {
        dim_agent_questions::register_interactive_question(
            &questions,
            serde_json::from_value(json!({
                "branchId": branch,
                "requestId": "r",
                "callId": call,
                "questions": [{
                    "question": "Proceed?",
                    "options": [{"label": "Yes"}, {"label": "No"}]
                }]
            }))
            .unwrap(),
        )
        .unwrap()
    };

    let small = register("main", "one");
    small.notify_published();
    let first = next_live_notice(&mut client).await;
    assert_eq!(first.waiting.len(), 1);

    let large = register("main", &"x".repeat(4 * 1024 * 1024));
    large.notify_published();
    let large_state = read_live(&mut client, &sid, "main").await;
    assert_eq!(large_state.waiting.len(), 2);

    let probe = register("probe", "after-large");
    probe.notify_published();
    let probe_notice = settled(
        "oversized live snapshot is skipped without stalling subsequent notices",
        async {
            loop {
                let snap = next_live_notice(&mut client).await;
                if snap.branch_id == "probe" {
                    break snap;
                }
            }
        },
    )
    .await;
    assert_eq!(probe_notice.waiting.len(), 1);

    drop(probe);
    drop(large);
    drop(small);
    let cleared = read_live(&mut client, &sid, "main").await;
    assert!(cleared.waiting.is_empty());
    let delivered_cleared = settled(
        "cleared snapshot after oversized snapshot is delivered without resubscribing",
        async {
            loop {
                let snap = next_live_notice(&mut client).await;
                if snap.branch_id == "main" && snap.revision >= cleared.revision {
                    break snap;
                }
            }
        },
    )
    .await;
    assert_eq!(delivered_cleared, cleared);

    let another = register("main", "another");
    another.notify_published();
    let current = read_live(&mut client, &sid, "main").await;
    assert_eq!(current.waiting.len(), 1);
    let delivered_next = settled(
        "new small snapshot after oversized snapshot is delivered without resubscribing",
        async {
            loop {
                let snap = next_live_notice(&mut client).await;
                if snap.branch_id == "main" && snap.revision >= current.revision {
                    break snap;
                }
            }
        },
    )
    .await;
    assert_eq!(delivered_next, current);

    drop(another);
    assert_ok(&client.rpc("daemon.ping", json!({})).await);
    server.shutdown();
    server.join().await.unwrap();
}

struct MultiTurnBatchModel {
    turns: std::sync::Mutex<std::collections::VecDeque<Vec<ToolCall>>>,
}

impl MultiTurnBatchModel {
    fn new(turns: Vec<Vec<ToolCall>>) -> Self {
        Self {
            turns: std::sync::Mutex::new(turns.into()),
        }
    }
}

impl ModelDriver for MultiTurnBatchModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let user_turn =
            dim_agent_capabilities::defaults::adapters::EchoModel::last_message(&request)
                .is_some_and(|message| message.role == dim_agent_types::Role::User);
        let calls = if user_turn {
            self.turns.lock().unwrap().pop_front().unwrap_or_default()
        } else {
            Vec::new()
        };
        Box::pin(async move {
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: "multi-batch".into(),
            })];
            if calls.is_empty() {
                chunks.push(Ok(ModelChunk::Text("done".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id: "multi-batch".into(),
                    reason: ModelStopReason::EndTurn,
                }));
                return Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream);
            }
            for call in calls {
                chunks.push(Ok(ModelChunk::ToolStart {
                    id: call.id.clone(),
                    name: call.name.clone(),
                }));
                chunks.push(Ok(ModelChunk::ToolUse(call)));
            }
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: "multi-batch".into(),
                reason: ModelStopReason::ToolUse,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct BlockingExclusiveTool {
    entered: Notify,
    release: Notify,
}

impl ToolDriver for BlockingExclusiveTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut def = dim_agent_capabilities::tool_registry::definition(
            "slow_exclusive",
            "Blocking exclusive tool",
            json!({"type": "object"}),
        );
        def.risk = Some("read".into());
        vec![def]
    }

    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        ToolConcurrency::Exclusive
    }

    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            self.entered.notify_one();
            tokio::select! {
                _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                _ = self.release.notified() => Ok(ToolResult::text("exclusive output")),
            }
        })
    }
}

#[derive(Default)]
struct LiveHookSources {
    callbacks: std::sync::Mutex<Vec<HookCallbackRegistration>>,
}

impl ReadHookSources for LiveHookSources {
    fn sources(
        &self,
        _: &std::path::Path,
        _: CancellationToken,
    ) -> HostFuture<'_, HookSourcesSnapshot> {
        Box::pin(async move {
            Ok(HookSourcesSnapshot {
                sources: vec![HookSourceSnapshot {
                    id: HookSourceId::User,
                    path: None,
                    enabled: true,
                    state: HookSourceState::Missing,
                    document: None,
                }],
            })
        })
    }

    fn home(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn callbacks(&self) -> Vec<HookCallbackRegistration> {
        self.callbacks.lock().unwrap().clone()
    }
}

fn live_question_call(id: &str, text: &str) -> ToolCall {
    let input = serde_json::from_value(json!({
        "questions": [{
            "question": text,
            "options": [{"label": "Yes"}, {"label": "No"}]
        }]
    }))
    .unwrap();
    ToolCall {
        id: id.into(),
        name: "ask_user".into(),
        input,
    }
}

async fn reconnect_actionable_questions(
    server: &RunningServer,
    sid: &str,
    branch: &str,
) -> (Client, ToolLiveSnapshot, Vec<(String, String, String)>) {
    let mut client = Client::new_version_offering(server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let live = read_live(&mut client, sid, branch).await;
    let pending = client
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": branch}),
        )
        .await;
    assert_ok(&pending);
    let waiting: std::collections::HashSet<(&str, &str)> = live
        .waiting
        .iter()
        .map(|item| (item.request_id.as_str(), item.call_id.as_str()))
        .collect();
    let mut actionable = Vec::new();
    for batch in pending["result"]["batches"].as_array().unwrap() {
        let request_id = batch["requestId"].as_str().unwrap();
        for call in batch["calls"].as_array().unwrap() {
            let call_id = call["id"].as_str().unwrap();
            if waiting.contains(&(request_id, call_id)) {
                let prompt = call["input"]["questions"][0]["question"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                actionable.push((request_id.to_owned(), call_id.to_owned(), prompt));
            }
        }
    }
    (client, live, actionable)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exclusive_tool_gates_following_question_until_eligible_or_denied_across_reconnect() {
    let store = Store::new();
    let hook_home = temp_dir("tool-live-exclusive-hook-home-");
    let platform = HostPlatform::from_facts(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "test",
            reason: "test".into(),
        })
        .unwrap()
        .with_home(hook_home.path()),
    )
    .unwrap();
    let hook_sources = Arc::new(LiveHookSources::default());
    let gate_deny = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_entered = Arc::new(Notify::new());
    let hook_release = Arc::new(Notify::new());
    {
        let gate_deny = gate_deny.clone();
        let hook_entered = hook_entered.clone();
        let hook_release = hook_release.clone();
        hook_sources
            .callbacks
            .lock()
            .unwrap()
            .push(HookCallbackRegistration {
                id: 1,
                plugin: "test-exclusive-question-guard".into(),
                event: CallbackHookEvent::PreToolUse,
                matcher: Some("ask_user".into()),
                timeout_ms: Some(10_000),
                on_failure: OnFailure::Block,
                lifetime: CancellationToken::new(),
                callback: Arc::new(move |_event, _cancelled| {
                    let gate_deny = gate_deny.clone();
                    let hook_entered = hook_entered.clone();
                    let hook_release = hook_release.clone();
                    Box::pin(async move {
                        if gate_deny.load(std::sync::atomic::Ordering::SeqCst) {
                            hook_entered.notify_one();
                            hook_release.notified().await;
                            Ok(HookCallbackReply {
                                decision: Some(HookCallbackDecision::Deny),
                                reason: Some("blocked by PreToolUse".into()),
                                ..HookCallbackReply::default()
                            })
                        } else {
                            Ok(HookCallbackReply::default())
                        }
                    })
                }),
            });
    }

    let exclusive = Arc::new(BlockingExclusiveTool {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let model = Arc::new(MultiTurnBatchModel::new(vec![
        vec![
            ToolCall {
                id: "ex-1".into(),
                name: "slow_exclusive".into(),
                input: Default::default(),
            },
            live_question_call("q-eligible", "Ship after write?"),
        ],
        vec![
            ToolCall {
                id: "ex-2".into(),
                name: "slow_exclusive".into(),
                input: Default::default(),
            },
            live_question_call("q-denied", "Denied after write?"),
        ],
    ]));
    let sources_for_builder = hook_sources.clone();
    let server = launch_inner_with_model(
        exclusive.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        move |builder| {
            builder
                .process_value(Arc::new(platform))
                .session_value(Arc::new(HookSources::new(sources_for_builder)));
            dim_agent_capabilities::hooks::install(builder);
            dim_agent_questions::install(builder);
        },
    )
    .await
    .unwrap();

    let mut client = Client::new_version_offering(&server, false, 4, &[TOOL_LIVE_FEATURE]).await;
    let mut watcher = Client::new_version(&server, false, 4).await;
    assert_ok(&watcher.rpc("session.attention.watch", json!({})).await);

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "interactive": true,
                "tools": ["slow_exclusive", "ask_user"],
                "permissionPolicy": {"allowedTools": ["slow_exclusive", "ask_user"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "turn 1"}),
            )
            .await,
    );
    settled(
        "slow_exclusive entered for turn 1",
        exclusive.entered.notified(),
    )
    .await;
    let asked_1 = step(&mut client, "tool-call").await;
    let request_1 = asked_1["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut gated_live = read_live(&mut client, &sid, "main").await;
    while gated_live.batch.is_none() {
        gated_live = next_live_notice_newer(&mut client, gated_live.revision).await;
    }
    assert!(gated_live.waiting.is_empty(), "{gated_live:?}");
    assert_eq!(
        gated_live.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "ex-1".into(),
                phase: ToolLivePhase::Active,
            },
            ToolLiveCall {
                call_id: "q-eligible".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    assert_eq!(
        watcher.rpc("session.attention.list", json!({})).await["result"]["branches"],
        json!([])
    );
    assert!(
        watcher
            .notices
            .iter()
            .all(|n| n["method"] != "session.attention.changed")
    );
    let premature = client
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_1,
                "callId": "q-eligible",
                "answers": [{"questionId": "1", "selected": ["Yes"]}]
            }),
        )
        .await;
    assert_eq!(app_error(&premature), "question_not_pending");

    let pending_1 = client
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&pending_1);
    assert_eq!(pending_1["result"]["batches"].as_array().unwrap().len(), 1);
    let cut_1 = pending_1["result"]["through"].as_u64().unwrap();

    let (mut reconnected_gated, reconnect_live_1, actionable_1) =
        reconnect_actionable_questions(&server, &sid, "main").await;
    assert!(reconnect_live_1.waiting.is_empty());
    assert!(actionable_1.is_empty());

    exclusive.release.notify_one();
    let mut eligible_live = gated_live.clone();
    while eligible_live.waiting.is_empty() {
        eligible_live = next_live_notice_newer(&mut client, eligible_live.revision).await;
    }
    assert_eq!(
        eligible_live.waiting,
        vec![ToolLiveWaiting {
            request_id: request_1.clone(),
            call_id: "q-eligible".into(),
        }]
    );
    assert_eq!(
        eligible_live.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "ex-1".into(),
                phase: ToolLivePhase::Ended,
            },
            ToolLiveCall {
                call_id: "q-eligible".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    let mut reconnected_notice = reconnect_live_1;
    while reconnected_notice.waiting.is_empty() {
        reconnected_notice =
            next_live_notice_newer(&mut reconnected_gated, reconnected_notice.revision).await;
    }
    assert_eq!(reconnected_notice.waiting, eligible_live.waiting);
    let attention = watcher.notice("session.attention.changed").await;
    assert_eq!(attention["params"]["pendingQuestionCount"], 1);

    let (mut reconnected_eligible, reconnect_live_2, actionable_2) =
        reconnect_actionable_questions(&server, &sid, "main").await;
    assert_eq!(reconnect_live_2.waiting, eligible_live.waiting);
    assert_eq!(
        actionable_2,
        vec![(
            request_1.clone(),
            "q-eligible".to_owned(),
            "Ship after write?".to_owned()
        )]
    );

    assert_ok(
        &reconnected_eligible
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_1,
                    "callId": "q-eligible",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );
    let mut cleared_1 = eligible_live;
    while !cleared_1.waiting.is_empty() || cleared_1.batch.is_some() {
        cleared_1 = next_live_notice_newer(&mut client, cleared_1.revision).await;
    }
    let cleared_attention = watcher.notice("session.attention.changed").await;
    assert_eq!(cleared_attention["params"]["pendingQuestionCount"], 0);
    let result_1 = step(&mut client, "tool-result").await;
    let results_1 = result_1["event"]["data"]["results"].as_array().unwrap();
    assert_eq!(results_1[0]["call_id"], "ex-1");
    assert_eq!(results_1[1]["call_id"], "q-eligible");
    assert_eq!(
        results_1[1]["result"]["content"],
        "User answered:\n1. Ship after write?\n   -> Yes"
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let same_cut_1 = client
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main", "through": cut_1}),
        )
        .await;
    assert_eq!(same_cut_1["result"], pending_1["result"]);
    assert_eq!(
        client
            .rpc(
                "session.question.pending",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await["result"]["batches"],
        json!([])
    );
    drop(reconnected_gated);
    drop(reconnected_eligible);

    gate_deny.store(true, std::sync::atomic::Ordering::SeqCst);
    client.notices.clear();
    watcher.notices.clear();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "turn 2"}),
            )
            .await,
    );
    settled(
        "slow_exclusive entered for turn 2",
        exclusive.entered.notified(),
    )
    .await;
    settled(
        "PreToolUse hook entered for turn 2",
        hook_entered.notified(),
    )
    .await;
    let asked_2 = step(&mut client, "tool-call").await;
    let request_2 = asked_2["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut turn2_live = read_live(&mut client, &sid, "main").await;
    while turn2_live.batch.is_none() {
        turn2_live = next_live_notice_newer(&mut client, turn2_live.revision).await;
    }
    assert!(turn2_live.waiting.is_empty());
    let pending_2 = client
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&pending_2);
    assert_eq!(pending_2["result"]["batches"].as_array().unwrap().len(), 1);
    let cut_2 = pending_2["result"]["through"].as_u64().unwrap();

    let (reconnected_before_deny, live_before_deny, actionable_before_deny) =
        reconnect_actionable_questions(&server, &sid, "main").await;
    assert!(live_before_deny.waiting.is_empty());
    assert!(actionable_before_deny.is_empty());
    drop(reconnected_before_deny);

    exclusive.release.notify_one();
    let mut ex2_ended = turn2_live;
    while !ex2_ended.batch.as_ref().is_some_and(|batch| {
        batch
            .calls
            .iter()
            .any(|call| call.call_id == "ex-2" && call.phase == ToolLivePhase::Ended)
    }) {
        ex2_ended = next_live_notice_newer(&mut client, ex2_ended.revision).await;
    }
    assert!(ex2_ended.waiting.is_empty());
    assert_eq!(
        ex2_ended.batch.as_ref().unwrap().calls,
        vec![
            ToolLiveCall {
                call_id: "ex-2".into(),
                phase: ToolLivePhase::Ended,
            },
            ToolLiveCall {
                call_id: "q-denied".into(),
                phase: ToolLivePhase::Pending,
            },
        ]
    );
    let premature_2 = client
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_2,
                "callId": "q-denied",
                "declined": true
            }),
        )
        .await;
    assert_eq!(app_error(&premature_2), "question_not_pending");
    let (reconnected_mid_deny, live_mid_deny, actionable_mid_deny) =
        reconnect_actionable_questions(&server, &sid, "main").await;
    assert!(live_mid_deny.waiting.is_empty());
    assert!(actionable_mid_deny.is_empty());
    drop(reconnected_mid_deny);

    hook_release.notify_one();
    let mut turn2_done = ex2_ended;
    while turn2_done.batch.is_some() {
        turn2_done = next_live_notice_newer(&mut client, turn2_done.revision).await;
        assert!(turn2_done.waiting.is_empty());
    }
    let result_2 = step(&mut client, "tool-result").await;
    let results_2 = result_2["event"]["data"]["results"].as_array().unwrap();
    assert_eq!(results_2[0]["call_id"], "ex-2");
    assert_eq!(results_2[1]["call_id"], "q-denied");
    assert_eq!(results_2[1]["result"]["isError"], json!(true));
    assert!(
        results_2[1]["result"]["content"]
            .as_str()
            .unwrap()
            .contains("blocked by PreToolUse")
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    assert!(
        client
            .notices
            .iter()
            .filter(|n| is_tool_live_notice(n))
            .all(|n| parse_live_notice(n).waiting.is_empty()),
        "denied question must never enter live waiting"
    );
    assert!(
        watcher
            .notices
            .iter()
            .all(|n| n["method"] != "session.attention.changed"),
        "denied question must never emit attention notices"
    );
    let same_cut_2 = client
        .rpc(
            "session.question.pending",
            json!({"sessionId": sid, "branchId": "main", "through": cut_2}),
        )
        .await;
    assert_eq!(same_cut_2["result"], pending_2["result"]);
    assert_eq!(
        client
            .rpc(
                "session.question.pending",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await["result"]["batches"],
        json!([])
    );

    server.shutdown();
    server.join().await.unwrap();
}
