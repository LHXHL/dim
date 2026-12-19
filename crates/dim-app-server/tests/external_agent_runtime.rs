use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use dim_agent_capabilities::adapters::MockTools;
use dim_agent_capabilities::defaults;
use dim_agent_capabilities::external_agent::{
    AvailabilityState, CommitBatchReply, CommitBatchRequest, ConfigEntry, ConfigListReply,
    ConfigListRequest, ConfigPatchReply, ConfigPatchRequest, ConfigScope, DescribeReply,
    DescribeRequest, EmitProgressReply, EmitProgressRequest, ExternalAgentError,
    ExternalApprovalDecision, ExternalModelEntry, ExternalStepFact, ExternalToolCallResult,
    FEATURE_AGENT_DRIVERS_V1, PROTOCOL_VERSION, ProbeReply, ProbeRequest, ProgressKind,
    QuestionItem, QuestionOption, RequestApprovalReply, RequestApprovalRequest,
    RequestQuestionReply, RequestQuestionRequest, SERVICE_EXTERNAL_TURN_SINK, SessionCloseReply,
    SessionCloseRequest, TurnOutcome, TurnRunReply, TurnRunRequest,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::{ApprovalCallData, ROOT_BRANCH_ID, ToolCall, ToolResult, Usage};
use dim_app_server::{RunningServer, ServerConfig, serve};
use futures_util::{SinkExt, StreamExt};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, TypeKey};
use rutis_bridge::session::{
    HostDispatch, Reply as BridgeReply, Value as BridgeValue, call_service, host_key,
};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct WsClient {
    ws: WsStream,
    next_id: u64,
    notices: Vec<Value>,
    features: Vec<String>,
}

impl WsClient {
    async fn connect(server: &RunningServer) -> Self {
        let addr = server.websocket_address.expect("websocket address");
        let url = format!("ws://{addr}/ws");
        let (ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .expect("websocket connect");
        let mut client = Self {
            ws,
            next_id: 0,
            notices: Vec::new(),
            features: Vec::new(),
        };
        let hello = client
            .rpc(
                "hello",
                json!({
                    "protocolVersion": 4,
                    "clientKind": "cli",
                    "clientName": "external-agent-test"
                }),
            )
            .await;
        assert!(hello.get("result").is_some(), "hello failed: {hello}");
        client.features = hello["result"]["features"]
            .as_array()
            .expect("hello features")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.ws
            .send(Message::Text(payload.to_string().into()))
            .await
            .expect("ws send");
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(15), self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for reply to {method}"))
                .expect("ws open")
                .expect("ws frame");
            let Message::Text(text) = msg else {
                continue;
            };
            let frame: Value = serde_json::from_str(&text).expect("json frame");
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                return frame;
            }
            self.notices.push(frame);
        }
    }

    async fn next_notice<F>(&mut self, mut predicate: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        if let Some(pos) = self.notices.iter().position(&mut predicate) {
            return self.notices.remove(pos);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for notice; buffered notices: {:?}",
                self.notices
            );
            let msg = tokio::time::timeout(remaining, self.ws.next())
                .await
                .expect("notice timeout")
                .expect("ws open")
                .expect("ws frame");
            let Message::Text(text) = msg else {
                continue;
            };
            let frame: Value = serde_json::from_str(&text).expect("json frame");
            if predicate(&frame) {
                return frame;
            }
            self.notices.push(frame);
        }
    }
}

fn assert_ok(reply: &Value) {
    assert!(
        reply.get("result").is_some(),
        "expected ok reply, got: {reply}"
    );
}

fn app_error(reply: &Value) -> &str {
    reply["error"]["data"]["appError"]
        .as_str()
        .unwrap_or_else(|| panic!("expected appError in reply: {reply}"))
}

#[derive(Clone)]
enum MockTurnBehavior {
    StreamAndCommit {
        resume_token: Option<String>,
    },
    RequestApproval,
    RequestQuestion,
    HangUntilCancelled {
        started: Arc<Notify>,
        cleaned_up: Arc<AtomicBool>,
    },
    HoldOnApproval {
        approval_sent: Arc<Notify>,
    },
}

struct MockDriverState {
    describe: DescribeReply,
    behavior: Mutex<MockTurnBehavior>,
    recorded_turns: Mutex<Vec<TurnRunRequest>>,
    recorded_closes: Mutex<Vec<String>>,
    last_approval: Mutex<Option<RequestApprovalReply>>,
    last_question: Mutex<Option<RequestQuestionReply>>,
    config_revision: Mutex<u64>,
    config_entries: Mutex<BTreeMap<String, ConfigEntry>>,
}

impl MockDriverState {
    fn new(driver_id: &str, behavior: MockTurnBehavior) -> Arc<Self> {
        let mut entries = BTreeMap::new();
        entries.insert(
            "srv-1".into(),
            ConfigEntry {
                id: "srv-1".into(),
                name: "docs".into(),
                scope: ConfigScope::User,
                enabled: true,
                editable: true,
                summary: "Documentation MCP".into(),
                redacted_fields: vec!["token".into()],
            },
        );
        Arc::new(Self {
            describe: DescribeReply {
                driver_id: driver_id.to_owned(),
                display_name: "Mock External Agent".into(),
                description: "Mock pluggable runtime for tests".into(),
                protocol_version: PROTOCOL_VERSION,
                config_domains: vec!["mcp".into(), "skills".into()],
                multi_root_cwd: true,
                subagents: true,
            },
            behavior: Mutex::new(behavior),
            recorded_turns: Mutex::new(Vec::new()),
            recorded_closes: Mutex::new(Vec::new()),
            last_approval: Mutex::new(None),
            last_question: Mutex::new(None),
            config_revision: Mutex::new(1),
            config_entries: Mutex::new(entries),
        })
    }

    fn set_behavior(&self, behavior: MockTurnBehavior) {
        *self.behavior.lock().unwrap() = behavior;
    }
}

struct MockExternalAgentService {
    ctx: Ctx,
    state: Arc<MockDriverState>,
}

fn bridge_err(error: ExternalAgentError) -> rutis_bridge::session::Error {
    let data = serde_json::to_value(&error).ok();
    rutis_bridge::exports::failure("ExternalAgentError", error.code(), error.to_string(), data)
}

fn decode_single_arg<T: serde::de::DeserializeOwned>(
    args: BridgeValue,
) -> Result<T, rutis_bridge::session::Error> {
    let items = args.list()?;
    if items.len() != 1 {
        return Err(bridge_err(ExternalAgentError::InvalidInput {
            message: format!("expected 1 argument, got {}", items.len()),
        }));
    }
    let json = items.into_iter().next().unwrap().json()?;
    serde_json::from_value(json).map_err(|error| {
        bridge_err(ExternalAgentError::InvalidInput {
            message: error.to_string(),
        })
    })
}

impl HostDispatch for MockExternalAgentService {
    fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
        let state = self.state.clone();
        let ctx = self.ctx.clone();
        match method {
            "describe" => {
                let _: DescribeRequest = decode_single_arg(args)?;
                let value = serde_json::to_value(&state.describe).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "probe" => {
                let _: ProbeRequest = decode_single_arg(args)?;
                let reply = ProbeReply {
                    availability: AvailabilityState::Ready,
                    cli_version: Some("1.2.3".into()),
                    detail: None,
                    models: vec![ExternalModelEntry {
                        model_id: "mock-v1".into(),
                        display_name: "Mock V1".into(),
                        reasoning_efforts: vec!["low".into(), "high".into()],
                        context_window: Some(128_000),
                    }],
                    default_model_id: Some("mock-v1".into()),
                };
                let value = serde_json::to_value(&reply).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "configList" => {
                let req: ConfigListRequest = decode_single_arg(args)?;
                let rev = format!("rev-{}", *state.config_revision.lock().unwrap());
                let entries = if req.domain == "mcp" {
                    state
                        .config_entries
                        .lock()
                        .unwrap()
                        .values()
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                let value = serde_json::to_value(ConfigListReply {
                    revision: rev,
                    entries,
                })
                .unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "configPatch" => {
                let req: ConfigPatchRequest = decode_single_arg(args)?;
                let mut rev = state.config_revision.lock().unwrap();
                let current = format!("rev-{}", *rev);
                if let Some(expected) = &req.expected_revision
                    && expected != &current
                {
                    return Err(bridge_err(ExternalAgentError::RevisionConflict {
                        message: format!("expected {expected}, current is {current}"),
                    }));
                }
                if let Some(entry) = state.config_entries.lock().unwrap().get_mut(&req.entry_id)
                    && let Some(enabled) = req.patch.get("enabled").and_then(Value::as_bool)
                {
                    entry.enabled = enabled;
                }
                *rev += 1;
                let next = format!("rev-{}", *rev);
                let value = serde_json::to_value(ConfigPatchReply { revision: next }).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "sessionClose" => {
                let req: SessionCloseRequest = decode_single_arg(args)?;
                state.recorded_closes.lock().unwrap().push(req.session_id);
                let value = serde_json::to_value(SessionCloseReply {}).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "turnRun" => {
                let req: TurnRunRequest = decode_single_arg(args)?;
                state.recorded_turns.lock().unwrap().push(req.clone());
                let behavior = state.behavior.lock().unwrap().clone();
                Ok(BridgeValue::cancellable_future(async move {
                    let reply = run_mock_turn(ctx, state, req, behavior).await?;
                    let value = serde_json::to_value(&reply).unwrap();
                    Ok(value.into())
                }))
            }
            other => Err(bridge_err(ExternalAgentError::Unsupported {
                message: format!("unknown method {other}"),
            })),
        }
    }
}

async fn run_mock_turn(
    ctx: Ctx,
    state: Arc<MockDriverState>,
    req: TurnRunRequest,
    behavior: MockTurnBehavior,
) -> Result<TurnRunReply, rutis_bridge::session::Error> {
    match behavior {
        MockTurnBehavior::StreamAndCommit { resume_token } => {
            let _: EmitProgressReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "emitProgress",
                (EmitProgressRequest {
                    turn_id: req.turn_id.clone(),
                    kind: ProgressKind::Thinking,
                    part_id: "think-1".into(),
                    call_id: None,
                    delta: "analyzing...".into(),
                },),
            )
            .await?;
            let _: EmitProgressReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "emitProgress",
                (EmitProgressRequest {
                    turn_id: req.turn_id.clone(),
                    kind: ProgressKind::Text,
                    part_id: "text-1".into(),
                    call_id: None,
                    delta: "working on it".into(),
                },),
            )
            .await?;
            let _: EmitProgressReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "emitProgress",
                (EmitProgressRequest {
                    turn_id: req.turn_id.clone(),
                    kind: ProgressKind::ToolOutput,
                    part_id: "tool-1".into(),
                    call_id: Some("call-1".into()),
                    delta: "file contents".into(),
                },),
            )
            .await?;
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id.clone(),
                    events: vec![
                        ExternalStepFact::Thinking {
                            delta: "planned solution".into(),
                        },
                        ExternalStepFact::ToolUseStart {
                            call_id: "call-1".into(),
                            name: "read_file".into(),
                        },
                        ExternalStepFact::ToolCall {
                            calls: vec![ToolCall {
                                id: "call-1".into(),
                                name: "read_file".into(),
                                input: serde_json::Map::from_iter([(
                                    "path".into(),
                                    json!("README.md"),
                                )]),
                            }],
                        },
                        ExternalStepFact::ToolCompleted {
                            call_id: "call-1".into(),
                            result: ToolResult::text("readme content"),
                        },
                        ExternalStepFact::ToolResult {
                            results: vec![ExternalToolCallResult {
                                call_id: "call-1".into(),
                                result: ToolResult::text("readme content"),
                            }],
                        },
                        ExternalStepFact::Text {
                            delta: "done implementing".into(),
                        },
                        ExternalStepFact::ModelUsage {
                            usage: Usage {
                                prompt_tokens: 42.0,
                                completion_tokens: 18.0,
                                total_tokens: 60.0,
                                cache_read_tokens: None,
                                cache_write_tokens: None,
                                reasoning_tokens: None,
                                cost: None,
                                currency: None,
                            },
                        },
                    ],
                },),
            )
            .await?;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token,
            })
        }
        MockTurnBehavior::RequestApproval => {
            let reply: RequestApprovalReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestApproval",
                (RequestApprovalRequest {
                    turn_id: req.turn_id.clone(),
                    call: ApprovalCallData {
                        name: "shell".into(),
                        input: serde_json::Map::from_iter([("cmd".into(), json!("echo hi"))]),
                    },
                    reason: "Run echo command".into(),
                    env: Some("local".into()),
                },),
            )
            .await?;
            *state.last_approval.lock().unwrap() = Some(reply.clone());
            let summary = match reply.decision {
                ExternalApprovalDecision::Allow => "approved",
                ExternalApprovalDecision::Deny => "denied",
            };
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id,
                    events: vec![ExternalStepFact::Text {
                        delta: summary.into(),
                    }],
                },),
            )
            .await?;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token: None,
            })
        }
        MockTurnBehavior::RequestQuestion => {
            let reply: RequestQuestionReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestQuestion",
                (RequestQuestionRequest {
                    turn_id: req.turn_id.clone(),
                    questions: vec![QuestionItem {
                        id: Some("q1".into()),
                        header: Some("Target".into()),
                        question: "Which target?".into(),
                        options: vec![
                            QuestionOption {
                                label: "Alpha".into(),
                                description: Some("First target".into()),
                            },
                            QuestionOption {
                                label: "Beta".into(),
                                description: Some("Second target".into()),
                            },
                        ],
                        multi_select: false,
                        allow_custom: true,
                    }],
                },),
            )
            .await?;
            *state.last_question.lock().unwrap() = Some(reply.clone());
            let text = if reply.declined {
                "declined".to_owned()
            } else {
                reply
                    .answers
                    .as_ref()
                    .and_then(|answers| answers.first())
                    .and_then(|answer| answer.selected.first())
                    .cloned()
                    .unwrap_or_default()
            };
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id,
                    events: vec![ExternalStepFact::Text { delta: text }],
                },),
            )
            .await?;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token: None,
            })
        }
        MockTurnBehavior::HangUntilCancelled {
            started,
            cleaned_up,
        } => {
            struct CleanupGuard(Arc<AtomicBool>);
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let _guard = CleanupGuard(cleaned_up);
            started.notify_waiters();
            std::future::pending::<()>().await;
            unreachable!()
        }
        MockTurnBehavior::HoldOnApproval { approval_sent } => {
            approval_sent.notify_waiters();
            let _ = call_service::<RequestApprovalReply>(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestApproval",
                (RequestApprovalRequest {
                    turn_id: req.turn_id,
                    call: ApprovalCallData {
                        name: "shell".into(),
                        input: serde_json::Map::new(),
                    },
                    reason: "Needs approval before crash".into(),
                    env: None,
                },),
            )
            .await;
            std::future::pending::<()>().await;
            unreachable!()
        }
    }
}

struct MockExternalAgentPlugin {
    service_name: String,
    state: Arc<MockDriverState>,
}

impl DynPlugin for MockExternalAgentPlugin {
    fn name(&self) -> &str {
        "MockExternalAgentPlugin"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![host_key(SERVICE_EXTERNAL_TURN_SINK).erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let service_name = self.service_name.clone();
        let state = self.state.clone();
        Box::pin(async move {
            let service: Arc<dyn HostDispatch> = Arc::new(MockExternalAgentService {
                ctx: ctx.clone(),
                state,
            });
            ctx.provide_at(host_key(&service_name), service)?;
            Ok(Effect::Done)
        })
    }
}

async fn start_server(with_questions: bool) -> (tempfile::TempDir, RunningServer) {
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-agent-")
        .tempdir()
        .expect("temp dir");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    if with_questions {
        dim_agent_questions::install(&mut builder);
    }
    let config = ServerConfig {
        database_path: Some(dir.path().join("dimcode.sqlite")),
        file_roots: vec![dir.path().to_path_buf()],
        ..Default::default()
    };
    let server = serve(builder, config).await.expect("server start");
    (dir, server)
}

async fn wait_for_agent(client: &mut WsClient, agent_id: &str, present: bool) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let reply = client.rpc("agent.list", json!({})).await;
        assert_ok(&reply);
        let found = reply["result"]
            .as_array()
            .expect("agents list")
            .iter()
            .find(|agent| agent["agentId"] == agent_id)
            .cloned();
        if found.is_some() == present {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for agent {agent_id} present={present}; list={reply}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn create_attached_session(
    client: &mut WsClient,
    cwd: &std::path::Path,
    agent_id: Option<&str>,
) -> String {
    let mut params = json!({ "cwd": cwd.to_str().unwrap() });
    if let Some(agent_id) = agent_id {
        params["agentId"] = json!(agent_id);
    }
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let attached = client
        .rpc("session.attach", json!({ "sessionId": session_id }))
        .await;
    assert_ok(&attached);
    session_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_passthrough_rpcs_and_unload_isolation() {
    let (_dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    assert!(
        client
            .features
            .iter()
            .any(|feature| feature == FEATURE_AGENT_DRIVERS_V1),
        "hello must advertise {FEATURE_AGENT_DRIVERS_V1}; got {:?}",
        client.features
    );

    let initial = client.rpc("agent.list", json!({})).await;
    assert_ok(&initial);
    let agents = initial["result"].as_array().unwrap();
    assert_eq!(agents.len(), 1);
    assert!(agents[0].get("driver").is_none());
    let native_agent_id = agents[0]["agentId"].as_str().unwrap().to_owned();

    let not_ext = client
        .rpc("agent.driver.probe", json!({ "agentId": native_agent_id }))
        .await;
    assert_eq!(app_error(&not_ext), "agent_not_external");

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::StreamAndCommit { resume_token: None },
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });

    let discovered = wait_for_agent(&mut client, "external:mock", true)
        .await
        .expect("external:mock discovered");
    assert_eq!(discovered["name"], "Mock External Agent");
    assert_eq!(discovered["driver"]["driverId"], "mock");
    assert_eq!(discovered["driver"]["protocolVersion"], 1);
    assert_eq!(
        discovered["driver"]["configDomains"],
        json!(["mcp", "skills"])
    );
    assert_eq!(discovered["driver"]["multiRootCwd"], true);
    assert_eq!(discovered["driver"]["subagents"], true);

    let probe = client
        .rpc("agent.driver.probe", json!({ "agentId": "external:mock" }))
        .await;
    assert_ok(&probe);
    assert_eq!(probe["result"]["availability"], "ready");
    assert_eq!(probe["result"]["cliVersion"], "1.2.3");
    assert_eq!(probe["result"]["defaultModelId"], "mock-v1");
    assert_eq!(probe["result"]["models"][0]["modelId"], "mock-v1");

    let list_mcp = client
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_ok(&list_mcp);
    assert_eq!(list_mcp["result"]["revision"], "rev-1");
    assert_eq!(list_mcp["result"]["entries"][0]["id"], "srv-1");
    assert_eq!(list_mcp["result"]["entries"][0]["enabled"], true);

    let unsupported = client
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "unsupported-domain" }),
        )
        .await;
    assert_eq!(app_error(&unsupported), "unsupported");

    let conflict = client
        .rpc(
            "agent.driver.config.patch",
            json!({
                "agentId": "external:mock",
                "domain": "mcp",
                "scope": "user",
                "entryId": "srv-1",
                "patch": { "enabled": false },
                "expectedRevision": "rev-999"
            }),
        )
        .await;
    assert_eq!(app_error(&conflict), "revision_conflict");

    let patched = client
        .rpc(
            "agent.driver.config.patch",
            json!({
                "agentId": "external:mock",
                "domain": "mcp",
                "scope": "user",
                "entryId": "srv-1",
                "patch": { "enabled": false },
                "expectedRevision": "rev-1"
            }),
        )
        .await;
    assert_ok(&patched);
    assert_eq!(patched["result"]["revision"], "rev-2");

    let list_after = client
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_ok(&list_after);
    assert_eq!(list_after["result"]["entries"][0]["enabled"], false);

    let close_managed = client
        .rpc("agent.close", json!({ "agentId": "external:mock" }))
        .await;
    assert_eq!(app_error(&close_managed), "agent_driver_managed");

    plugin.dispose().await.expect("dispose mock plugin");
    wait_for_agent(&mut client, "external:mock", false).await;

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_run_streams_progress_commits_facts_persists_resume_and_closes_session() {
    let (dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::StreamAndCommit {
            resume_token: Some("tok-turn-1".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
                "text": "first prompt"
            }),
        )
        .await;
    assert_ok(&submitted);

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let saw_progress = client
        .notices
        .iter()
        .any(|notice| notice["method"] == "session.model.progress");
    assert!(
        saw_progress,
        "expected session.model.progress notifications; got {:?}",
        client.notices
    );

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    let kinds: Vec<String> = events
        .iter()
        .map(|ev| {
            format!(
                "{}/{}",
                ev["type"].as_str().unwrap(),
                ev["name"].as_str().unwrap()
            )
        })
        .collect();
    for expected in [
        "turn/start",
        "step/model-start",
        "step/thinking",
        "step/tool-use-start",
        "step/tool-call",
        "step/tool-completed",
        "step/tool-result",
        "step/text",
        "model/usage",
        "step/model-output-end",
        "turn/end",
    ] {
        assert!(
            kinds.iter().any(|kind| kind == expected),
            "missing {expected} in history kinds: {kinds:?}"
        );
    }
    let tool_call_id = events
        .iter()
        .find(|ev| ev["type"] == "step" && ev["name"] == "tool-call")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let tool_result = events
        .iter()
        .find(|ev| ev["type"] == "step" && ev["name"] == "tool-result")
        .unwrap();
    assert_eq!(tool_result["data"]["call_event_id"], tool_call_id);

    state.set_behavior(MockTurnBehavior::StreamAndCommit {
        resume_token: Some("tok-turn-2".into()),
    });
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "second prompt"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].session_id, turns[1].session_id);
    assert_eq!(turns[0].resume_token, None);
    assert_eq!(turns[1].resume_token.as_deref(), Some("tok-turn-1"));
    assert!(
        !turns[0].execution.cwd.starts_with(r"\\?\"),
        "cwd must never carry Windows verbatim prefix: {}",
        turns[0].execution.cwd
    );

    let closed_ext_session = turns[0].session_id.clone();
    assert_ok(
        &client
            .rpc("session.close", json!({ "sessionId": session_id }))
            .await,
    );
    let closes = state.recorded_closes.lock().unwrap().clone();
    assert!(
        closes.contains(&closed_ext_session),
        "expected sessionClose for {closed_ext_session}; got {closes:?}"
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_approval_allow_and_deny_round_trip() {
    let (dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    let state = MockDriverState::new("mock", MockTurnBehavior::RequestApproval);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run shell"
                }),
            )
            .await,
    );

    let approval_event = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;
    let approval_id = approval_event["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(approval_event["params"]["reason"], "Run echo command");
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "requestId": approval_id,
                    "decision": "allow"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert_eq!(
        state
            .last_approval
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .decision,
        ExternalApprovalDecision::Allow
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run shell denied"
                }),
            )
            .await,
    );
    let approval_event = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;
    let approval_id = approval_event["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "requestId": approval_id,
                    "decision": "deny"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let denied = state.last_approval.lock().unwrap().clone().unwrap();
    assert_eq!(denied.decision, ExternalApprovalDecision::Deny);
    assert!(denied.reason.is_some());

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_question_answer_and_decline_round_trip() {
    let (dir, server) = start_server(true).await;
    let mut client = WsClient::connect(&server).await;

    let state = MockDriverState::new("mock", MockTurnBehavior::RequestQuestion);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "ask me"
                }),
            )
            .await,
    );
    let asked = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["event"]["type"] == "step"
                && notice["params"]["event"]["name"] == "tool-call"
                && notice["params"]["event"]["data"]["calls"][0]["name"] == "ask_user"
        })
        .await;
    let request_id = asked["params"]["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let call_id = asked["params"]["event"]["data"]["calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let pending = client
        .rpc(
            "session.question.pending",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&pending);
    assert_eq!(pending["result"]["batches"].as_array().unwrap().len(), 1);

    assert_ok(
        &client
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "requestId": request_id,
                    "callId": call_id,
                    "answers": [{ "questionId": "q1", "selected": ["Beta"] }]
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let answered = state.last_question.lock().unwrap().clone().unwrap();
    assert!(!answered.declined);
    assert_eq!(answered.answers.unwrap()[0].selected, vec!["Beta"]);

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "ask me again"
                }),
            )
            .await,
    );
    let asked = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["event"]["type"] == "step"
                && notice["params"]["event"]["name"] == "tool-call"
                && notice["params"]["event"]["data"]["calls"][0]["name"] == "ask_user"
        })
        .await;
    let request_id = asked["params"]["event"]["data"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let call_id = asked["params"]["event"]["data"]["calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "requestId": request_id,
                    "callId": call_id,
                    "declined": true
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let declined = state.last_question.lock().unwrap().clone().unwrap();
    assert!(declined.declined);
    assert!(declined.answers.is_none());

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_teardown_aborts_turn_and_settles_cancelled() {
    let (dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    let started = Arc::new(Notify::new());
    let cleaned_up = Arc::new(AtomicBool::new(false));
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HangUntilCancelled {
            started: started.clone(),
            cleaned_up: cleaned_up.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let notified = started.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "long running task"
                }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(5), notified)
        .await
        .expect("turn started");

    assert_ok(
        &client
            .rpc(
                "session.stop",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert!(
        cleaned_up.load(Ordering::SeqCst),
        "cancellation must trigger plugin teardown"
    );

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let turn_end = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .expect("turn/end event");
    assert_eq!(turn_end["data"]["status"], "cancelled");

    let cancelled_turn_id = state.recorded_turns.lock().unwrap()[0].turn_id.clone();
    let late_commit: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: cancelled_turn_id,
            events: vec![ExternalStepFact::Text {
                delta: "late".into(),
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&late_commit.unwrap_err()).code(),
        "turn_inactive"
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_unload_mid_turn_settles_failed_cancels_approval_and_leaves_native_healthy() {
    let (dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    let approval_sent = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldOnApproval {
            approval_sent: approval_sent.clone(),
        },
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let ext_session = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let native_session = create_attached_session(&mut client, dir.path(), None).await;

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": ext_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "wait for approval then crash"
                }),
            )
            .await,
    );
    let _approval_request = client
        .next_notice(|notice| {
            notice["method"] == "approval.request" && notice["params"]["sessionId"] == ext_session
        })
        .await;

    plugin
        .dispose()
        .await
        .expect("simulate plugin crash/unload");

    let approval_cancelled = client
        .next_notice(|notice| {
            notice["method"] == "approval.cancelled" && notice["params"]["sessionId"] == ext_session
        })
        .await;
    assert_eq!(approval_cancelled["method"], "approval.cancelled");

    let turn_end = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["sessionId"] == ext_session
                && notice["params"]["event"]["type"] == "turn"
                && notice["params"]["event"]["name"] == "end"
        })
        .await;
    assert_eq!(turn_end["params"]["event"]["data"]["status"], "failed");

    wait_for_agent(&mut client, "external:mock", false).await;

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": native_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "hello native dim"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": native_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let native_history = client
        .rpc(
            "session.history",
            json!({ "sessionId": native_session, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&native_history);
    let native_end = native_history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .expect("native turn end");
    assert_eq!(native_end["data"]["status"], "completed");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_and_session_fork_isolate_external_session_id_and_clear_resume_token() {
    let (dir, server) = start_server(false).await;
    let mut client = WsClient::connect(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::StreamAndCommit {
            resume_token: Some("tok-root-1".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "root turn 1"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let root_history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&root_history);
    let fork_at = root_history["result"]["events"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["sequence"]
        .as_u64()
        .unwrap();

    state.set_behavior(MockTurnBehavior::StreamAndCommit {
        resume_token: Some("tok-alt-1".into()),
    });
    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": session_id,
                "parentBranchId": ROOT_BRANCH_ID,
                "at": fork_at,
                "prompt": "alt turn 1",
                "title": "alt"
            }),
        )
        .await;
    assert_ok(&created_branch);
    let alt_branch = created_branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": alt_branch }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": alt_branch,
                    "text": "alt turn 2"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": alt_branch }),
            )
            .await,
    );

    let forked = client
        .rpc(
            "session.fork",
            json!({
                "sessionId": session_id,
                "at": fork_at
            }),
        )
        .await;
    assert_ok(&forked);
    let forked_session = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({ "sessionId": forked_session }))
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": forked_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "forked session turn 1"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": forked_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "root turn 2"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let turns = state.recorded_turns.lock().unwrap().clone();
    assert!(
        turns.len() >= 4,
        "expected at least 4 turns, got {}",
        turns.len()
    );
    let root_turn_1 = &turns[0];
    let alt_turn = turns
        .iter()
        .find(|t| {
            t.input.content.iter().any(|b| match b {
                dim_agent_types::ContentBlock::Text { text } => text.contains("alt turn 1"),
                _ => false,
            })
        })
        .expect("alt branch turn");
    let forked_turn = turns
        .iter()
        .find(|t| {
            t.input.content.iter().any(|b| match b {
                dim_agent_types::ContentBlock::Text { text } => {
                    text.contains("forked session turn 1")
                }
                _ => false,
            })
        })
        .expect("forked session turn");
    let root_turn_2 = turns.last().unwrap();

    assert_ne!(
        alt_turn.session_id, root_turn_1.session_id,
        "child branch must allocate a fresh external sessionId"
    );
    assert_eq!(
        alt_turn.resume_token, None,
        "first turn on child branch must have resumeToken = None"
    );
    assert_ne!(
        forked_turn.session_id, root_turn_1.session_id,
        "forked session must allocate a fresh external sessionId"
    );
    assert_eq!(
        forked_turn.resume_token, None,
        "first turn on forked session must have resumeToken = None"
    );
    assert_eq!(
        root_turn_2.session_id, root_turn_1.session_id,
        "parent branch must retain its original external sessionId"
    );
    assert_eq!(
        root_turn_2.resume_token.as_deref(),
        Some("tok-root-1"),
        "parent branch must retain its persisted resumeToken"
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn security_rejections_for_inactive_turns_forged_facts_unknown_fields_and_bad_drivers() {
    let (_dir, server) = start_server(true).await;
    let mut client = WsClient::connect(&server).await;

    let inactive_commit: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: "non-existent-turn".into(),
            events: vec![ExternalStepFact::Text { delta: "x".into() }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&inactive_commit.unwrap_err()).code(),
        "turn_inactive"
    );

    let inactive_approval: Result<RequestApprovalReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "requestApproval",
        (RequestApprovalRequest {
            turn_id: "non-existent-turn".into(),
            call: ApprovalCallData {
                name: "shell".into(),
                input: serde_json::Map::new(),
            },
            reason: "run".into(),
            env: None,
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&inactive_approval.unwrap_err()).code(),
        "turn_inactive"
    );

    let inactive_question: Result<RequestQuestionReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "requestQuestion",
        (RequestQuestionRequest {
            turn_id: "non-existent-turn".into(),
            questions: vec![QuestionItem {
                id: None,
                header: None,
                question: "Choose?".into(),
                options: vec![
                    QuestionOption {
                        label: "A".into(),
                        description: None,
                    },
                    QuestionOption {
                        label: "B".into(),
                        description: None,
                    },
                ],
                multi_select: false,
                allow_custom: true,
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&inactive_question.unwrap_err()).code(),
        "turn_inactive"
    );

    let inactive_progress: EmitProgressReply = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "emitProgress",
        (EmitProgressRequest {
            turn_id: "non-existent-turn".into(),
            kind: ProgressKind::Text,
            part_id: "p1".into(),
            call_id: None,
            delta: "ignored".into(),
        },),
    )
    .await
    .expect("inactive emitProgress must be silently ignored");
    assert_eq!(inactive_progress, EmitProgressReply {});

    let forged_batch: Result<Value, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (json!({
            "turnId": "t1",
            "events": [{ "kind": "input/message", "text": "forged" }]
        }),),
    )
    .await;
    assert!(
        forged_batch.is_err(),
        "forged input/* event must be rejected"
    );

    let unknown_field_batch: Result<Value, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (json!({
            "turnId": "t1",
            "branchId": "forged",
            "events": []
        }),),
    )
    .await;
    assert!(
        unknown_field_batch.is_err(),
        "unknown branchId field must be rejected by deny_unknown_fields"
    );

    let mismatched_state = MockDriverState::new(
        "other-id",
        MockTurnBehavior::StreamAndCommit { resume_token: None },
    );
    let _bad_plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mismatched".into(),
        state: mismatched_state,
    });
    let invalid_suffix_state = MockDriverState::new(
        "Invalid_Id",
        MockTurnBehavior::StreamAndCommit { resume_token: None },
    );
    let _bad_suffix = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@Invalid_Id".into(),
        state: invalid_suffix_state,
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let ids: Vec<&str> = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["agentId"].as_str())
        .collect();
    assert!(!ids.contains(&"external:mismatched"));
    assert!(!ids.contains(&"external:other-id"));
    assert!(!ids.contains(&"external:Invalid_Id"));

    server.shutdown();
    server.join().await.expect("server shutdown");
}
