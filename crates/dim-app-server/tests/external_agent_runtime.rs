use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use dim_agent_capabilities::agent_loop::external_agent::{
    AvailabilityState, CommitBatchReply, CommitBatchRequest, ConfigEntry, ConfigListReply,
    ConfigListRequest, ConfigPatchReply, ConfigPatchRequest, ConfigScope, DescribeReply,
    DescribeRequest, EmitProgressReply, EmitProgressRequest, ExternalAgentError,
    ExternalApprovalDecision, ExternalHistoryPart, ExternalHistoryRole, ExternalModelEntry,
    ExternalStepFact, ExternalToolCallResult, FEATURE_AGENT_DRIVERS_V1, PROTOCOL_VERSION,
    ProbeReply, ProbeRequest, ProgressKind, QuestionItem, QuestionOption, RequestApprovalReply,
    RequestApprovalRequest, RequestQuestionReply, RequestQuestionRequest,
    SERVICE_EXTERNAL_TURN_SINK, SessionCloseReply, SessionCloseRequest, TurnOutcome, TurnRunReply,
    TurnRunRequest,
};
use dim_agent_capabilities::agent_loop::input_queue::{
    SubmitCheckReply, SubmitChecks, SubmitEntry,
};
use dim_agent_capabilities::defaults;
use dim_agent_capabilities::defaults::adapters::MockTools;
use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature, Names};
use dim_agent_types::{ApprovalCallData, ROOT_BRANCH_ID, ToolCall, ToolContent, ToolResult, Usage};
use dim_app_server::{RunningServer, ServerConfig, serve};
use futures_util::{SinkExt, StreamExt};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::{
    HostDispatch, Reference as BridgeRef, Reply as BridgeReply, Value as BridgeValue, call_service,
    host_key, settle,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[cfg(unix)]
type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
type LocalStream = tokio::net::windows::named_pipe::NamedPipeClient;

enum Transport {
    Ws(Box<WsStream>),
    Local(BufReader<LocalStream>),
}

struct RpcClient {
    transport: Transport,
    next_id: u64,
    notices: Vec<Value>,
    features: Vec<String>,
}

impl RpcClient {
    async fn connect_bare_ws(server: &RunningServer) -> Self {
        let addr = server.websocket_address.expect("websocket address");
        let url = format!("ws://{addr}/ws");
        let (ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .expect("websocket connect");
        Self::handshake(Transport::Ws(Box::new(ws))).await
    }

    async fn connect_local(server: &RunningServer) -> Self {
        Self::connect_local_with_features(server, &[]).await
    }

    async fn connect_local_with_features(server: &RunningServer, features: &[&str]) -> Self {
        Self::connect_local_version(server, features, 4).await
    }

    async fn connect_local_version(
        server: &RunningServer,
        features: &[&str],
        version: u32,
    ) -> Self {
        #[cfg(unix)]
        let stream = {
            let path = server.unix_path.as_ref().expect("unix socket path");
            tokio::net::UnixStream::connect(path)
                .await
                .expect("unix socket connect")
        };
        #[cfg(windows)]
        let stream = {
            let pipe = server.pipe_name.as_deref().expect("named pipe name");
            tokio::net::windows::named_pipe::ClientOptions::new()
                .open(pipe)
                .expect("named pipe connect")
        };
        Self::handshake_with_features(Transport::Local(BufReader::new(stream)), features, version)
            .await
    }

    async fn connect_web(local: &mut Self) -> Self {
        let opened = local.rpc("web.open", json!({})).await;
        assert_ok(&opened);
        let url = opened["result"]["url"].as_str().expect("web url");
        let (origin_url, bootstrap) = url.split_once("/#bootstrap=").expect("bootstrap token");
        let address = origin_url.trim_start_matches("http://");

        let http = reqwest::Client::new();
        let response = http
            .post(format!("{origin_url}/api/auth/exchange"))
            .header("Origin", origin_url)
            .json(&json!({ "token": bootstrap }))
            .send()
            .await
            .expect("web auth exchange");
        assert!(
            response.status().is_success(),
            "web auth exchange failed: {}",
            response.status()
        );
        let cookie = response
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .expect("dim_web cookie")
            .to_str()
            .expect("cookie header")
            .split(';')
            .next()
            .expect("cookie pair")
            .to_owned();

        let mut request = format!("ws://{address}/ws")
            .into_client_request()
            .expect("ws request");
        request
            .headers_mut()
            .insert("Origin", origin_url.parse().expect("origin header"));
        request
            .headers_mut()
            .insert("Cookie", cookie.parse().expect("cookie header"));
        let (ws, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("web ws connect");
        Self::handshake(Transport::Ws(Box::new(ws))).await
    }

    async fn handshake(transport: Transport) -> Self {
        Self::handshake_with_features(transport, &[], 4).await
    }

    async fn handshake_with_features(
        transport: Transport,
        features: &[&str],
        version: u32,
    ) -> Self {
        let mut client = Self {
            transport,
            next_id: 0,
            notices: Vec::new(),
            features: Vec::new(),
        };
        let mut params = json!({
            "protocolVersion": version,
            "clientKind": "cli",
            "clientName": "external-agent-test"
        });
        if !features.is_empty() {
            params["features"] = json!(features);
        }
        let hello = client.rpc("hello", params).await;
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

    async fn send_frame(&mut self, payload: &Value) {
        match &mut self.transport {
            Transport::Ws(ws) => {
                ws.send(Message::Text(payload.to_string().into()))
                    .await
                    .expect("ws send");
            }
            Transport::Local(reader) => {
                let mut frame = serde_json::to_vec(payload).expect("json frame");
                frame.push(b'\n');
                reader
                    .get_mut()
                    .write_all(&frame)
                    .await
                    .expect("local send");
            }
        }
    }

    async fn read_frame(&mut self, timeout: Duration) -> Value {
        match &mut self.transport {
            Transport::Ws(ws) => loop {
                let msg = tokio::time::timeout(timeout, ws.next())
                    .await
                    .expect("ws frame timeout")
                    .expect("ws open")
                    .expect("ws frame");
                let Message::Text(text) = msg else {
                    continue;
                };
                return serde_json::from_str(&text).expect("json frame");
            },
            Transport::Local(reader) => {
                let mut line = String::new();
                let n = tokio::time::timeout(timeout, reader.read_line(&mut line))
                    .await
                    .expect("local frame timeout")
                    .expect("local read");
                assert_ne!(n, 0, "local stream closed unexpectedly");
                serde_json::from_str(&line).expect("json frame")
            }
        }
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
        self.send_frame(&payload).await;
        loop {
            let frame = self.read_frame(Duration::from_secs(15)).await;
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                return frame;
            }
            self.notices.push(frame);
        }
    }

    async fn rpc_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Option<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_frame(&payload).await;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let frame: Value = match &mut self.transport {
                Transport::Ws(ws) => match tokio::time::timeout(remaining, ws.next()).await {
                    Ok(Some(Ok(Message::Text(text)))) => {
                        serde_json::from_str(&text).expect("json frame")
                    }
                    Ok(Some(Ok(_))) => continue,
                    Err(_) => return None,
                    other => panic!("unexpected ws state: {other:?}"),
                },
                Transport::Local(reader) => {
                    let mut line = String::new();
                    match tokio::time::timeout(remaining, reader.read_line(&mut line)).await {
                        Ok(Ok(n)) if n > 0 => serde_json::from_str(&line).expect("json frame"),
                        Err(_) => return None,
                        other => panic!("unexpected local state: {other:?}"),
                    }
                }
            };
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                return Some(frame);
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
            let frame = self.read_frame(remaining).await;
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
        oversized_progress: bool,
    },
    RecordChoiceWithTool {
        call_id: String,
        choice: String,
        tool_output: String,
        summary_text: String,
        resume_token: Option<String>,
    },
    SimpleText {
        text: String,
        resume_token: Option<String>,
    },
    RequestApproval,
    RequestQuestion,
    DelayedCleanupOnApprovalCancel {
        cleanup_started: Arc<Notify>,
        release_cleanup: Arc<Notify>,
        approval_unblocked: Arc<AtomicBool>,
        cleaned_up: Arc<AtomicBool>,
    },
    DelayedCleanupOnQuestionCancel {
        cleanup_started: Arc<Notify>,
        release_cleanup: Arc<Notify>,
        question_unblocked: Arc<AtomicBool>,
        cleaned_up: Arc<AtomicBool>,
    },
    HoldOnApproval {
        approval_sent: Arc<Notify>,
    },
    HoldTurnOpen {
        turn_started: Arc<Notify>,
        release_turn: Arc<Notify>,
    },
    ReturnEarlyWithOutstandingApproval {
        allow_return: Arc<Notify>,
        prompt_done: Arc<Notify>,
        prompt_error_code: Arc<Mutex<Option<String>>>,
    },
    ReturnEarlyWithOutstandingQuestion {
        allow_return: Arc<Notify>,
        prompt_done: Arc<Notify>,
        prompt_error_code: Arc<Mutex<Option<String>>>,
    },
}

#[derive(Clone, Default)]
enum MockCloseBehavior {
    #[default]
    Ack,
    Fail {
        message: String,
    },
    HoldUntilReleased {
        started: Arc<Notify>,
        release: Arc<Notify>,
        acknowledged: Arc<AtomicBool>,
    },
}

struct DescribeHold {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

struct MockDriverState {
    describe: DescribeReply,
    describe_hold: Mutex<Option<DescribeHold>>,
    behavior: Mutex<MockTurnBehavior>,
    close_behavior: Mutex<MockCloseBehavior>,
    recorded_turns: Mutex<Vec<TurnRunRequest>>,
    recorded_raw_turns: Mutex<Vec<Value>>,
    recorded_closes: Mutex<Vec<String>>,
    last_approval: Mutex<Option<RequestApprovalReply>>,
    last_question: Mutex<Option<RequestQuestionReply>>,
    config_revision: Mutex<u64>,
    config_entries: Mutex<BTreeMap<String, ConfigEntry>>,
    probe_calls: AtomicUsize,
    config_list_calls: AtomicUsize,
    config_patch_calls: AtomicUsize,
    tool_executions: AtomicUsize,
}

impl MockDriverState {
    fn new(driver_id: &str, behavior: MockTurnBehavior) -> Arc<Self> {
        Self::with_options(driver_id, "Mock External Agent", true, behavior)
    }

    fn with_options(
        driver_id: &str,
        display_name: &str,
        prior_history: bool,
        behavior: MockTurnBehavior,
    ) -> Arc<Self> {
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
                display_name: display_name.to_owned(),
                description: "Mock pluggable runtime for tests".into(),
                protocol_version: PROTOCOL_VERSION,
                config_domains: vec!["mcp".into(), "skills".into()],
                multi_root_cwd: true,
                subagents: true,
                prior_history,
            },
            describe_hold: Mutex::new(None),
            behavior: Mutex::new(behavior),
            close_behavior: Mutex::new(MockCloseBehavior::Ack),
            recorded_turns: Mutex::new(Vec::new()),
            recorded_raw_turns: Mutex::new(Vec::new()),
            recorded_closes: Mutex::new(Vec::new()),
            last_approval: Mutex::new(None),
            last_question: Mutex::new(None),
            config_revision: Mutex::new(1),
            config_entries: Mutex::new(entries),
            probe_calls: AtomicUsize::new(0),
            config_list_calls: AtomicUsize::new(0),
            config_patch_calls: AtomicUsize::new(0),
            tool_executions: AtomicUsize::new(0),
        })
    }

    fn set_behavior(&self, behavior: MockTurnBehavior) {
        *self.behavior.lock().unwrap() = behavior;
    }

    fn set_close_behavior(&self, close_behavior: MockCloseBehavior) {
        *self.close_behavior.lock().unwrap() = close_behavior;
    }

    fn hold_describe(&self, started: Arc<Notify>, release: Arc<Notify>) {
        *self.describe_hold.lock().unwrap() = Some(DescribeHold { started, release });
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

fn decode_turn_run_args(
    args: BridgeValue,
) -> Result<(Value, TurnRunRequest, Option<BridgeRef>), rutis_bridge::session::Error> {
    let mut items = args.list()?;
    if items.is_empty() || items.len() > 2 {
        return Err(bridge_err(ExternalAgentError::InvalidInput {
            message: format!("expected 1 or 2 arguments, got {}", items.len()),
        }));
    }
    let cancel_ref = if items.len() == 2 {
        Some(items.pop().unwrap().reference()?)
    } else {
        None
    };
    let raw = items.remove(0).json()?;
    let decoded: TurnRunRequest = serde_json::from_value(raw.clone()).map_err(|error| {
        bridge_err(ExternalAgentError::InvalidInput {
            message: error.to_string(),
        })
    })?;
    Ok((raw, decoded, cancel_ref))
}

async fn wait_for_cancel(cancel_ref: Option<BridgeRef>) {
    let Some(reference) = cancel_ref else {
        std::future::pending::<()>().await;
        return;
    };
    if let Ok(reply) = reference.call(BridgeValue::List(Vec::new())) {
        let _ = settle(reply).await;
    }
}

impl HostDispatch for MockExternalAgentService {
    fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
        let state = self.state.clone();
        let ctx = self.ctx.clone();
        match method {
            "describe" => {
                let _: DescribeRequest = decode_single_arg(args)?;
                let value = serde_json::to_value(&state.describe).unwrap();
                let hold = state.describe_hold.lock().unwrap().take();
                Ok(BridgeValue::future(async move {
                    if let Some(hold) = hold {
                        hold.started.notify_waiters();
                        hold.release.notified().await;
                    }
                    Ok(value.into())
                }))
            }
            "probe" => {
                let _: ProbeRequest = decode_single_arg(args)?;
                state.probe_calls.fetch_add(1, Ordering::SeqCst);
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
                state.config_list_calls.fetch_add(1, Ordering::SeqCst);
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
                state.config_patch_calls.fetch_add(1, Ordering::SeqCst);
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
                let close_behavior = state.close_behavior.lock().unwrap().clone();
                Ok(BridgeValue::future(async move {
                    match close_behavior {
                        MockCloseBehavior::Ack => {
                            let value = serde_json::to_value(SessionCloseReply {}).unwrap();
                            Ok(value.into())
                        }
                        MockCloseBehavior::Fail { message } => {
                            Err(bridge_err(ExternalAgentError::ProcessFailed { message }))
                        }
                        MockCloseBehavior::HoldUntilReleased {
                            started,
                            release,
                            acknowledged,
                        } => {
                            let released = release.notified();
                            tokio::pin!(released);
                            released.as_mut().enable();
                            started.notify_waiters();
                            released.await;
                            acknowledged.store(true, Ordering::SeqCst);
                            let value = serde_json::to_value(SessionCloseReply {}).unwrap();
                            Ok(value.into())
                        }
                    }
                }))
            }
            "turnRun" => {
                let (raw, req, cancel_ref) = decode_turn_run_args(args)?;
                state.recorded_raw_turns.lock().unwrap().push(raw);
                state.recorded_turns.lock().unwrap().push(req.clone());
                let behavior = state.behavior.lock().unwrap().clone();
                Ok(BridgeValue::future(async move {
                    let reply = run_mock_turn(ctx, state, req, behavior, cancel_ref).await?;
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
    cancel_ref: Option<BridgeRef>,
) -> Result<TurnRunReply, rutis_bridge::session::Error> {
    match behavior {
        MockTurnBehavior::StreamAndCommit {
            resume_token,
            oversized_progress,
        } => {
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
                    delta: if oversized_progress {
                        "x".repeat(300 * 1024)
                    } else {
                        "working on it".into()
                    },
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
        MockTurnBehavior::RecordChoiceWithTool {
            call_id,
            choice,
            tool_output,
            summary_text,
            resume_token,
        } => {
            state.tool_executions.fetch_add(1, Ordering::SeqCst);
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id.clone(),
                    events: vec![
                        ExternalStepFact::ToolUseStart {
                            call_id: call_id.clone(),
                            name: "lookup".into(),
                        },
                        ExternalStepFact::ToolCall {
                            calls: vec![ToolCall {
                                id: call_id.clone(),
                                name: "lookup".into(),
                                input: serde_json::Map::from_iter([(
                                    "choice".into(),
                                    json!(choice),
                                )]),
                            }],
                        },
                        ExternalStepFact::ToolCompleted {
                            call_id: call_id.clone(),
                            result: ToolResult::text(tool_output.clone()),
                        },
                        ExternalStepFact::ToolResult {
                            results: vec![ExternalToolCallResult {
                                call_id,
                                result: ToolResult::text(tool_output),
                            }],
                        },
                        ExternalStepFact::Text {
                            delta: summary_text,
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
        MockTurnBehavior::SimpleText { text, resume_token } => {
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id.clone(),
                    events: vec![ExternalStepFact::Text { delta: text }],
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
                        input: serde_json::Map::from_iter([("command".into(), json!("echo hi"))]),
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
                    turn_id: req.turn_id.clone(),
                    events: vec![ExternalStepFact::Text {
                        delta: format!("approval:{summary}"),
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
                        header: Some("Mode".into()),
                        question: "Select mode".into(),
                        options: vec![
                            QuestionOption {
                                label: "Alpha".into(),
                                description: Some("First mode".into()),
                            },
                            QuestionOption {
                                label: "Beta".into(),
                                description: Some("Second mode".into()),
                            },
                        ],
                        multi_select: false,
                        allow_custom: true,
                    }],
                },),
            )
            .await?;
            *state.last_question.lock().unwrap() = Some(reply.clone());
            let summary = if reply.declined {
                "declined".to_owned()
            } else {
                reply
                    .answers
                    .as_ref()
                    .and_then(|answers| answers.first())
                    .map(|answer| answer.selected.join(","))
                    .unwrap_or_default()
            };
            let _: CommitBatchReply = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "commitBatch",
                (CommitBatchRequest {
                    turn_id: req.turn_id.clone(),
                    events: vec![ExternalStepFact::Text {
                        delta: format!("question:{summary}"),
                    }],
                },),
            )
            .await?;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token: None,
            })
        }
        MockTurnBehavior::DelayedCleanupOnApprovalCancel {
            cleanup_started,
            release_cleanup,
            approval_unblocked,
            cleaned_up,
        } => {
            let approval_result: Result<RequestApprovalReply, _> = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestApproval",
                (RequestApprovalRequest {
                    turn_id: req.turn_id.clone(),
                    call: ApprovalCallData {
                        name: "shell".into(),
                        input: serde_json::Map::from_iter([("command".into(), json!("sleep 60"))]),
                    },
                    reason: "Run long command".into(),
                    env: Some("local".into()),
                },),
            )
            .await;
            assert!(
                approval_result.is_err(),
                "approval must unblock with cancellation"
            );
            assert_eq!(
                ExternalAgentError::from_bridge(&approval_result.unwrap_err()).code(),
                "turn_inactive"
            );
            approval_unblocked.store(true, Ordering::SeqCst);
            wait_for_cancel(cancel_ref).await;
            let release = release_cleanup.notified();
            tokio::pin!(release);
            release.as_mut().enable();
            cleanup_started.notify_waiters();
            release.await;
            cleaned_up.store(true, Ordering::SeqCst);
            Ok(TurnRunReply {
                outcome: TurnOutcome::Cancelled,
                resume_token: None,
            })
        }
        MockTurnBehavior::DelayedCleanupOnQuestionCancel {
            cleanup_started,
            release_cleanup,
            question_unblocked,
            cleaned_up,
        } => {
            let question_result: Result<RequestQuestionReply, _> = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestQuestion",
                (RequestQuestionRequest {
                    turn_id: req.turn_id.clone(),
                    questions: vec![QuestionItem {
                        id: Some("q1".into()),
                        header: Some("Confirm".into()),
                        question: "Proceed?".into(),
                        options: vec![
                            QuestionOption {
                                label: "Yes".into(),
                                description: None,
                            },
                            QuestionOption {
                                label: "No".into(),
                                description: None,
                            },
                        ],
                        multi_select: false,
                        allow_custom: true,
                    }],
                },),
            )
            .await;
            assert!(
                question_result.is_err(),
                "question must unblock with cancellation"
            );
            assert_eq!(
                ExternalAgentError::from_bridge(&question_result.unwrap_err()).code(),
                "turn_inactive"
            );
            question_unblocked.store(true, Ordering::SeqCst);
            wait_for_cancel(cancel_ref).await;
            let release = release_cleanup.notified();
            tokio::pin!(release);
            release.as_mut().enable();
            cleanup_started.notify_waiters();
            release.await;
            cleaned_up.store(true, Ordering::SeqCst);
            Ok(TurnRunReply {
                outcome: TurnOutcome::Cancelled,
                resume_token: None,
            })
        }
        MockTurnBehavior::HoldOnApproval { approval_sent } => {
            approval_sent.notify_waiters();
            let _: Result<RequestApprovalReply, _> = call_service(
                &ctx,
                SERVICE_EXTERNAL_TURN_SINK,
                "requestApproval",
                (RequestApprovalRequest {
                    turn_id: req.turn_id.clone(),
                    call: ApprovalCallData {
                        name: "shell".into(),
                        input: serde_json::Map::new(),
                    },
                    reason: "Pending before unload".into(),
                    env: None,
                },),
            )
            .await;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Cancelled,
                resume_token: None,
            })
        }
        MockTurnBehavior::HoldTurnOpen {
            turn_started,
            release_turn,
        } => {
            turn_started.notify_waiters();
            tokio::select! {
                _ = release_turn.notified() => Ok(TurnRunReply {
                    outcome: TurnOutcome::Completed,
                    resume_token: None,
                }),
                _ = wait_for_cancel(cancel_ref) => Ok(TurnRunReply {
                    outcome: TurnOutcome::Cancelled,
                    resume_token: None,
                }),
            }
        }
        MockTurnBehavior::ReturnEarlyWithOutstandingApproval {
            allow_return,
            prompt_done,
            prompt_error_code,
        } => {
            let allow = allow_return.notified();
            tokio::pin!(allow);
            allow.as_mut().enable();
            let prompt_ctx = ctx.clone();
            let prompt_turn_id = req.turn_id.clone();
            tokio::spawn(async move {
                let result: Result<RequestApprovalReply, _> = call_service(
                    &prompt_ctx,
                    SERVICE_EXTERNAL_TURN_SINK,
                    "requestApproval",
                    (RequestApprovalRequest {
                        turn_id: prompt_turn_id,
                        call: ApprovalCallData {
                            name: "shell".into(),
                            input: serde_json::Map::from_iter([("command".into(), json!("ls"))]),
                        },
                        reason: "Outstanding approval when driver returns".into(),
                        env: Some("local".into()),
                    },),
                )
                .await;
                let code = result
                    .err()
                    .map(|err| ExternalAgentError::from_bridge(&err).code().to_owned());
                *prompt_error_code.lock().unwrap() = code;
                prompt_done.notify_waiters();
            });
            allow.await;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token: None,
            })
        }
        MockTurnBehavior::ReturnEarlyWithOutstandingQuestion {
            allow_return,
            prompt_done,
            prompt_error_code,
        } => {
            let allow = allow_return.notified();
            tokio::pin!(allow);
            allow.as_mut().enable();
            let prompt_ctx = ctx.clone();
            let prompt_turn_id = req.turn_id.clone();
            tokio::spawn(async move {
                let result: Result<RequestQuestionReply, _> = call_service(
                    &prompt_ctx,
                    SERVICE_EXTERNAL_TURN_SINK,
                    "requestQuestion",
                    (RequestQuestionRequest {
                        turn_id: prompt_turn_id,
                        questions: vec![QuestionItem {
                            id: Some("q-early".into()),
                            header: Some("Early".into()),
                            question: "Still pending?".into(),
                            options: vec![
                                QuestionOption {
                                    label: "Yes".into(),
                                    description: None,
                                },
                                QuestionOption {
                                    label: "No".into(),
                                    description: None,
                                },
                            ],
                            multi_select: false,
                            allow_custom: true,
                        }],
                    },),
                )
                .await;
                let code = result
                    .err()
                    .map(|err| ExternalAgentError::from_bridge(&err).code().to_owned());
                *prompt_error_code.lock().unwrap() = code;
                prompt_done.notify_waiters();
            });
            allow.await;
            Ok(TurnRunReply {
                outcome: TurnOutcome::Completed,
                resume_token: None,
            })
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
    start_server_with(with_questions, None).await
}

async fn start_server_with(
    with_questions: bool,
    feature: Option<Feature>,
) -> (tempfile::TempDir, RunningServer) {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private fixture permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-agent-")
        .tempdir()
        .expect("temp dir");
    let web_dir = dir.path().join("web-assets");
    std::fs::create_dir_all(&web_dir).expect("create web assets dir");
    std::fs::write(web_dir.join("index.html"), "<html></html>").expect("write index.html");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    if with_questions {
        dim_agent_questions::install(&mut builder);
    }
    if let Some(feature) = feature {
        builder.require_feature(feature);
    }
    let mut config = ServerConfig {
        database_path: Some(dir.path().join("dimcode.sqlite")),
        file_roots: vec![dir.path().to_path_buf()],
        web_assets: Some(web_dir),
        ..Default::default()
    };
    #[cfg(unix)]
    {
        config.unix_path = Some(dir.path().join("dim.sock"));
    }
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(r"\\.\pipe\dim-ext-agent-{}", uuid::Uuid::new_v4()));
    }
    let server = serve(builder, config).await.expect("server start");
    (dir, server)
}

async fn wait_for_agent(client: &mut RpcClient, agent_id: &str, present: bool) -> Option<Value> {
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

async fn wait_for_agent_display_name(
    client: &mut RpcClient,
    agent_id: &str,
    expected_name: &str,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let reply = client.rpc("agent.list", json!({})).await;
        assert_ok(&reply);
        if let Some(found) = reply["result"]
            .as_array()
            .expect("agents list")
            .iter()
            .find(|agent| agent["agentId"] == agent_id && agent["name"] == expected_name)
            .cloned()
        {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for agent {agent_id} name={expected_name}; list={reply}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn create_attached_session(
    client: &mut RpcClient,
    cwd: &std::path::Path,
    agent_id: Option<&str>,
) -> String {
    let mut params = json!({
        "cwd": cwd.to_str().unwrap(),
    });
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
async fn discovery_management_access_and_unload_isolation() {
    let (_dir, server) = start_server(false).await;
    let mut local = RpcClient::connect_local(&server).await;
    let mut bare_ws = RpcClient::connect_bare_ws(&server).await;
    let mut web_ws = RpcClient::connect_web(&mut local).await;

    assert!(
        local
            .features
            .iter()
            .any(|feature| feature == FEATURE_AGENT_DRIVERS_V1),
        "hello must advertise {FEATURE_AGENT_DRIVERS_V1}"
    );

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::StreamAndCommit {
            resume_token: None,
            oversized_progress: false,
        },
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });

    let discovered = wait_for_agent(&mut local, "external:mock", true)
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
    assert_eq!(discovered["driver"]["priorHistory"], true);

    let bare_probe = bare_ws
        .rpc("agent.driver.probe", json!({ "agentId": "external:mock" }))
        .await;
    assert_eq!(app_error(&bare_probe), "local_transport_required");

    let bare_list = bare_ws
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_eq!(app_error(&bare_list), "local_transport_required");

    let bare_patch = bare_ws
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
    assert_eq!(app_error(&bare_patch), "local_transport_required");

    let web_probe = web_ws
        .rpc("agent.driver.probe", json!({ "agentId": "external:mock" }))
        .await;
    assert_eq!(app_error(&web_probe), "unknown_method");

    let web_list = web_ws
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_eq!(app_error(&web_list), "unknown_method");

    let web_patch = web_ws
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
    assert_eq!(app_error(&web_patch), "unknown_method");
    assert!(
        !web_ws
            .features
            .iter()
            .any(|feature| feature == FEATURE_AGENT_DRIVERS_V1)
    );

    assert_eq!(
        state.probe_calls.load(Ordering::SeqCst),
        0,
        "unapproved transports must reject probe before plugin dispatch"
    );
    assert_eq!(
        state.config_list_calls.load(Ordering::SeqCst),
        0,
        "unapproved transports must reject config.list before plugin dispatch"
    );
    assert_eq!(
        state.config_patch_calls.load(Ordering::SeqCst),
        0,
        "unapproved transports must reject config.patch before plugin dispatch"
    );

    let probe = local
        .rpc("agent.driver.probe", json!({ "agentId": "external:mock" }))
        .await;
    assert_ok(&probe);
    assert_eq!(probe["result"]["availability"], "ready");
    assert_eq!(probe["result"]["cliVersion"], "1.2.3");
    assert_eq!(probe["result"]["defaultModelId"], "mock-v1");
    assert_eq!(probe["result"]["models"][0]["modelId"], "mock-v1");
    assert_eq!(state.probe_calls.load(Ordering::SeqCst), 1);

    let list_mcp = local
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_ok(&list_mcp);
    assert_eq!(list_mcp["result"]["revision"], "rev-1");
    assert_eq!(list_mcp["result"]["entries"][0]["id"], "srv-1");
    assert_eq!(list_mcp["result"]["entries"][0]["enabled"], true);

    let unsupported = local
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "unsupported-domain" }),
        )
        .await;
    assert_eq!(app_error(&unsupported), "unsupported");

    let conflict = local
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

    let patched = local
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

    let list_after = local
        .rpc(
            "agent.driver.config.list",
            json!({ "agentId": "external:mock", "domain": "mcp" }),
        )
        .await;
    assert_ok(&list_after);
    assert_eq!(list_after["result"]["entries"][0]["enabled"], false);

    let get_managed = local
        .rpc("agent.get", json!({ "agentId": "external:mock" }))
        .await;
    assert_ok(&get_managed);
    assert_eq!(get_managed["result"]["agentId"], "external:mock");
    assert!(get_managed["result"]["driver"].is_object());

    let update_managed = local
        .rpc(
            "agent.update",
            json!({
                "agentId": "external:mock",
                "profile": {
                    "name": "Mutated",
                    "description": "",
                    "systemPrompt": "",
                    "tools": []
                }
            }),
        )
        .await;
    assert_eq!(app_error(&update_managed), "agent_driver_managed");

    let delete_managed = local
        .rpc("agent.delete", json!({ "agentId": "external:mock" }))
        .await;
    assert_eq!(app_error(&delete_managed), "agent_driver_managed");

    let close_managed = local
        .rpc("agent.close", json!({ "agentId": "external:mock" }))
        .await;
    assert_eq!(app_error(&close_managed), "agent_driver_managed");

    plugin.dispose().await.expect("dispose mock plugin");
    wait_for_agent(&mut local, "external:mock", false).await;

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_run_streams_progress_commits_facts_persists_and_clears_resume_and_closes_session() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::StreamAndCommit {
            resume_token: Some("tok-turn-1".into()),
            oversized_progress: true,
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

    let progress_notices: Vec<&Value> = client
        .notices
        .iter()
        .filter(|notice| notice["method"] == "session.model.progress")
        .collect();
    assert!(
        !progress_notices.is_empty(),
        "expected session.model.progress notifications; got {:?}",
        client.notices
    );
    for notice in &progress_notices {
        if let Some(text) = notice["params"]["text"].as_str() {
            assert!(
                text.len() <= 256 * 1024,
                "progress buffer must stay bounded, got {} bytes",
                text.len()
            );
        }
    }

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
        "step/tool-use",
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
    let tool_completed = events
        .iter()
        .find(|ev| ev["type"] == "step" && ev["name"] == "tool-completed")
        .unwrap();
    let tool_result = events
        .iter()
        .find(|ev| ev["type"] == "step" && ev["name"] == "tool-result")
        .unwrap();
    assert_eq!(tool_completed["data"]["call_event_id"], tool_call_id);
    assert_eq!(tool_result["data"]["call_event_id"], tool_call_id);

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "clearing resume token".into(),
        resume_token: None,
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

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "third prompt"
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
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].session_id, turns[1].session_id);
    assert_eq!(turns[1].session_id, turns[2].session_id);
    assert_eq!(turns[0].resume_token, None);
    assert_eq!(turns[1].resume_token.as_deref(), Some("tok-turn-1"));
    assert_eq!(
        turns[2].resume_token, None,
        "returning resume_token = None on turn 2 must clear persisted token for turn 3"
    );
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
async fn explicit_session_close_awaits_acknowledgement_and_surfaces_failures() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::SimpleText {
            text: "ready to close".into(),
            resume_token: None,
        },
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let slow_session =
        create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": slow_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "turn before slow close"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": slow_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let slow_ext_id = state.recorded_turns.lock().unwrap()[0].session_id.clone();

    let slow_started = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let slow_acked = Arc::new(AtomicBool::new(false));
    state.set_close_behavior(MockCloseBehavior::HoldUntilReleased {
        started: slow_started.clone(),
        release: slow_release.clone(),
        acknowledged: slow_acked.clone(),
    });
    let slow_started_wait = slow_started.notified();
    tokio::pin!(slow_started_wait);
    slow_started_wait.as_mut().enable();

    let mut slow_closer = RpcClient::connect_local(&server).await;
    let slow_session_arg = slow_session.clone();
    let slow_close_task = tokio::spawn(async move {
        slow_closer
            .rpc("session.close", json!({ "sessionId": slow_session_arg }))
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), slow_started_wait)
        .await
        .expect("driver received sessionClose for slow session");
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(
        !slow_close_task.is_finished(),
        "session.close must not report completion while driver sessionClose is still pending beyond 2s"
    );
    assert!(!slow_acked.load(Ordering::SeqCst));

    slow_release.notify_waiters();
    let slow_reply = tokio::time::timeout(Duration::from_secs(5), slow_close_task)
        .await
        .expect("session.close finished after driver acknowledged")
        .expect("slow close task join");
    assert_ok(&slow_reply);
    assert!(slow_acked.load(Ordering::SeqCst));
    assert_eq!(
        state
            .recorded_closes
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == &slow_ext_id)
            .count(),
        1
    );

    let fail_session =
        create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": fail_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "turn before failing close"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": fail_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let fail_ext_id = state.recorded_turns.lock().unwrap()[1].session_id.clone();

    state.set_close_behavior(MockCloseBehavior::Fail {
        message: "driver failed to clean up session".into(),
    });
    let fail_reply = client
        .rpc("session.close", json!({ "sessionId": fail_session }))
        .await;
    assert!(
        fail_reply.get("error").is_some() && fail_reply.get("result").is_none(),
        "session.close must return an error when driver sessionClose fails: {fail_reply}"
    );
    assert_eq!(
        state
            .recorded_closes
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == &fail_ext_id)
            .count(),
        1
    );

    let disconnect_session =
        create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": disconnect_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "turn before disconnect during close"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": disconnect_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let dc_started = Arc::new(Notify::new());
    let dc_release = Arc::new(Notify::new());
    let dc_acked = Arc::new(AtomicBool::new(false));
    state.set_close_behavior(MockCloseBehavior::HoldUntilReleased {
        started: dc_started.clone(),
        release: dc_release.clone(),
        acknowledged: dc_acked.clone(),
    });
    let dc_started_wait = dc_started.notified();
    tokio::pin!(dc_started_wait);
    dc_started_wait.as_mut().enable();

    let mut dc_closer = RpcClient::connect_local(&server).await;
    let dc_session_arg = disconnect_session.clone();
    let dc_close_task = tokio::spawn(async move {
        dc_closer
            .rpc("session.close", json!({ "sessionId": dc_session_arg }))
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), dc_started_wait)
        .await
        .expect("driver received sessionClose before disconnect");
    plugin
        .dispose()
        .await
        .expect("simulate driver disconnect during sessionClose");

    let dc_reply = tokio::time::timeout(Duration::from_secs(5), dc_close_task)
        .await
        .expect("session.close settled on driver disconnect")
        .expect("disconnect close task join");
    assert!(
        dc_reply.get("error").is_some() && dc_reply.get("result").is_none(),
        "session.close must return an error if driver disconnects before ack: {dc_reply}"
    );
    assert!(!dc_acked.load(Ordering::SeqCst));

    dc_release.notify_waiters();
    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_approval_allow_and_deny_round_trip() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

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
    let turn = state.recorded_turns.lock().unwrap()[0].turn_id.clone();
    let expected =
        json!({"kind":"tool","turn_id":turn,"request_id":approval_id,"call_id":approval_id});
    assert_eq!(approval_event["params"]["source"], expected);
    serde_json::from_value::<dim_agent_types::BranchSource>(expected).unwrap();
    drop(client);
    let mut client = RpcClient::connect_local(&server).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session_id}))
            .await,
    );
    let replay = client
        .next_notice(|n| n["method"] == "approval.request")
        .await;
    assert_eq!(replay["params"], approval_event["params"]);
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
    let resolved = client
        .next_notice(|notice| notice["method"] == "approval.resolved")
        .await;
    assert_eq!(resolved["params"]["requestId"], approval_id);
    assert_eq!(resolved["params"]["decision"], "allow");
    assert!(resolved["params"].get("reason").is_none(), "{resolved}");
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let allowed = state.last_approval.lock().unwrap().clone().unwrap();
    assert_eq!(allowed.decision, ExternalApprovalDecision::Allow);
    assert_eq!(allowed.reason, None);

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
    let resolved = client
        .next_notice(|notice| notice["method"] == "approval.resolved")
        .await;
    assert_eq!(resolved["params"]["requestId"], approval_id);
    assert_eq!(resolved["params"]["decision"], "deny");
    assert!(resolved["params"].get("reason").is_none(), "{resolved}");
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
    assert_eq!(
        denied.reason.as_deref(),
        Some("Tool execution denied by user")
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run shell denied with reason"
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
    let oversized = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
                "requestId": approval_id,
                "decision": "deny",
                "reason": "x".repeat(dim_agent_types::ApprovalRespondData::MAX_REASON_BYTES + 1)
            }),
        )
        .await;
    assert_eq!(oversized["error"]["code"], -32602, "{oversized}");
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "requestId": approval_id,
                    "decision": "deny",
                    "reason": "  use staging instead  "
                }),
            )
            .await,
    );
    let resolved = client
        .next_notice(|notice| notice["method"] == "approval.resolved")
        .await;
    assert_eq!(resolved["params"]["requestId"], approval_id);
    assert_eq!(resolved["params"]["decision"], "deny");
    assert_eq!(resolved["params"]["reason"], "use staging instead");
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let denied_with_reason = state.last_approval.lock().unwrap().clone().unwrap();
    assert_eq!(denied_with_reason.decision, ExternalApprovalDecision::Deny);
    assert_eq!(
        denied_with_reason.reason.as_deref(),
        Some("Tool execution denied by user: use staging instead")
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run shell cancelled"
                }),
            )
            .await,
    );
    let approval_event = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;
    let cancelled_id = approval_event["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.stop", json!({ "sessionId": session_id }))
            .await,
    );
    let cancelled = client
        .next_notice(|notice| notice["method"] == "approval.cancelled")
        .await;
    assert_eq!(cancelled["params"]["requestId"], cancelled_id);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let late = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
                "requestId": cancelled_id,
                "decision": "deny",
                "reason": "late reason after stop"
            }),
        )
        .await;
    assert_eq!(late["error"]["code"], -32602, "{late}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_question_answer_and_decline_round_trip() {
    let (dir, server) = start_server(true).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut live_observer =
        RpcClient::connect_local_with_features(&server, &[dim_agent_types::TOOL_LIVE_FEATURE])
            .await;

    let state = MockDriverState::new("mock", MockTurnBehavior::RequestQuestion);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &live_observer
            .rpc("session.attach", json!({ "sessionId": session_id }))
            .await,
    );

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
    let live_waiting = live_observer
        .next_notice(|notice| {
            notice["method"] == "session.notice"
                && notice["params"]["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
        })
        .await;
    let waiting_snapshot: dim_agent_types::ToolLiveSnapshot =
        serde_json::from_value(live_waiting["params"]["data"].clone()).unwrap();
    assert!(waiting_snapshot.batch.is_none());
    assert_eq!(
        waiting_snapshot.waiting,
        vec![dim_agent_types::ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: call_id.clone(),
        }]
    );
    let live_read = live_observer
        .rpc(
            dim_agent_types::TOOL_LIVE_FEATURE,
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&live_read);
    assert_eq!(
        serde_json::from_value::<dim_agent_types::ToolLiveSnapshot>(live_read["result"].clone())
            .unwrap(),
        waiting_snapshot
    );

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
    let live_cleared = live_observer
        .next_notice(|notice| {
            notice["method"] == "session.notice"
                && notice["params"]["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
        })
        .await;
    let cleared_snapshot: dim_agent_types::ToolLiveSnapshot =
        serde_json::from_value(live_cleared["params"]["data"].clone()).unwrap();
    assert!(cleared_snapshot.revision > waiting_snapshot.revision);
    assert!(cleared_snapshot.waiting.is_empty());
    assert!(cleared_snapshot.batch.is_none());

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_rechecks_the_external_turn_before_writing() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut stopper = RpcClient::connect_local(&server).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let submit =
        |text: &str| json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"text":text,"mode":"queue"});
    let first = turn_started.notified();
    tokio::pin!(first);
    first.as_mut().enable();
    assert_ok(&client.rpc("session.submit", submit("first")).await);
    tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .unwrap();
    let turn_id = state.recorded_turns.lock().unwrap()[0].turn_id.clone();
    let target = json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"turnId":turn_id});
    let (held, resume) = dim_agent_capabilities::agent_loop::testing::hold_external_stop(turn_id);
    let pending = tokio::spawn(async move { stopper.rpc("session.stop", target).await });
    tokio::time::timeout(Duration::from_secs(30), held)
        .await
        .unwrap()
        .unwrap();

    let second = turn_started.notified();
    tokio::pin!(second);
    second.as_mut().enable();
    assert_ok(&client.rpc("session.submit", submit("second")).await);
    release_turn.notify_one();
    tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .unwrap();
    resume.send(()).unwrap();
    let reply = pending.await.unwrap();
    release_turn.notify_one();
    let branch = json!({"sessionId":id,"branchId":ROOT_BRANCH_ID});
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let history = client.rpc("session.history", branch).await;
    let events = history["result"]["events"].as_array().unwrap();
    let outcomes: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "turn" && e["name"] == "end")
        .map(|e| e["data"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(outcomes, ["completed", "completed"], "{reply}");
    assert!(!events.iter().any(|e| e["type"] == "stop"));
    assert_eq!(reply["result"], json!({"stopped":false}));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_stop_by_submission_id_covers_all_outcomes_and_turn_race() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut stopper = RpcClient::connect_local(&server).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;

    let sub_refused = uuid::Uuid::new_v4().to_string();
    let refused_stop = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_refused}),
        )
        .await;
    assert_eq!(
        refused_stop["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{refused_stop}"
    );
    let refused_submit = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": ROOT_BRANCH_ID,
                "submissionId": sub_refused,
                "mode": "queue",
                "text": "never run",
            }),
        )
        .await;
    assert_eq!(
        refused_submit["error"]["data"]["appError"], "submission_cancelled",
        "{refused_submit}"
    );

    let sub1 = uuid::Uuid::new_v4().to_string();
    let first = turn_started.notified();
    tokio::pin!(first);
    first.as_mut().enable();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "submissionId": sub1,
                    "mode": "queue",
                    "text": "first external turn",
                }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .unwrap();

    let sub_queued = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "submissionId": sub_queued,
                    "mode": "queue",
                    "text": "queued external",
                }),
            )
            .await,
    );
    let withdrawn = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_queued}),
        )
        .await;
    assert_eq!(withdrawn["result"]["stopped"], true, "{withdrawn}");
    assert_eq!(withdrawn["result"]["outcome"], "withdrawn", "{withdrawn}");
    assert!(withdrawn["result"]["sequence"].as_u64().is_some());

    let sub_steer = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "submissionId": sub_steer,
                    "mode": "steer",
                    "text": "steer during turn 1",
                }),
            )
            .await,
    );
    let steer_stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_steer}),
        )
        .await;
    assert_eq!(steer_stopped["result"]["stopped"], true, "{steer_stopped}");
    assert_eq!(
        steer_stopped["result"]["outcome"], "turnStopped",
        "{steer_stopped}"
    );
    assert!(steer_stopped["result"]["sequence"].as_u64().is_some());
    let steer_repeat = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_steer}),
        )
        .await;
    assert_eq!(
        steer_repeat["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{steer_repeat}"
    );

    let stopped_turn1 = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub1}),
        )
        .await;
    assert_eq!(stopped_turn1["result"]["stopped"], true, "{stopped_turn1}");
    assert_eq!(
        stopped_turn1["result"]["outcome"], "turnStopped",
        "{stopped_turn1}"
    );
    assert!(stopped_turn1["result"]["sequence"].as_u64().is_some());

    let sub2 = uuid::Uuid::new_v4().to_string();
    let second = turn_started.notified();
    tokio::pin!(second);
    second.as_mut().enable();
    let submitted2 = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": ROOT_BRANCH_ID,
                "submissionId": sub2,
                "mode": "queue",
                "text": "second external turn",
            }),
        )
        .await;
    assert_ok(&submitted2);
    let input_id2 = submitted2["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .unwrap();

    let (held, resume) = dim_agent_capabilities::agent_loop::testing::hold_external_stop(input_id2);
    let target = json!({"sessionId": id, "submissionId": sub2});
    let pending_stop = tokio::spawn(async move { stopper.rpc("session.stop", target).await });
    tokio::time::timeout(Duration::from_secs(30), held)
        .await
        .unwrap()
        .unwrap();

    let sub3 = uuid::Uuid::new_v4().to_string();
    let third = turn_started.notified();
    tokio::pin!(third);
    third.as_mut().enable();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "submissionId": sub3,
                    "mode": "queue",
                    "text": "third external turn",
                }),
            )
            .await,
    );
    release_turn.notify_one();
    tokio::time::timeout(Duration::from_secs(30), third)
        .await
        .unwrap();

    resume.send(()).unwrap();
    let stale_reply = pending_stop.await.unwrap();
    assert_eq!(
        stale_reply["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{stale_reply}"
    );

    release_turn.notify_one();
    let branch = json!({"sessionId": id, "branchId": ROOT_BRANCH_ID});
    assert_ok(&client.rpc("session.idle", branch.clone()).await);

    let history = client.rpc("session.history", branch).await;
    let events = history["result"]["events"].as_array().unwrap();
    let outcomes: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "turn" && e["name"] == "end")
        .map(|e| e["data"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes,
        ["cancelled", "completed", "completed"],
        "{events:?}"
    );
    let interrupts = events.iter().filter(|e| e["type"] == "stop").count();
    assert_eq!(interrupts, 1, "only turn 1 should record a stop/interrupt");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_wins_over_an_external_completion_before_dispatch() {
    complete_before_stop_dispatch(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_steer_during_running_turn_is_disarmed_without_stopping_running_turn() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: Arc::new(Notify::new()),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "queue",
                    "text": "request A",
                }),
            )
            .await,
    );
    wait_for_recorded_turns(&state, 1).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "steer",
                    "submissionId": sub_b,
                    "text": "cancelled B",
                }),
            )
            .await,
    );
    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_b}),
        )
        .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );
    let repeat_before_end = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_b}),
        )
        .await;
    assert_eq!(
        repeat_before_end["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat_before_end}"
    );
    release_turn.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(
        turns.len(),
        1,
        "disarmed steer B must not open a second turn"
    );
    assert!(!turn_input_text(&turns[0]).contains("cancelled B"));

    let sub_c = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "queue",
                    "submissionId": sub_c,
                    "text": "followup C",
                }),
            )
            .await,
    );
    wait_for_recorded_turns(&state, 2).await;
    let stop_b_during_c = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_b}),
        )
        .await;
    assert_eq!(
        stop_b_during_c["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{stop_b_during_c}"
    );
    release_turn.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 2);
    assert!(turn_input_text(&turns[1]).contains("followup C"));
    assert!(
        !turn_input_text(&turns[1]).contains("cancelled B"),
        "deleted steer B must not be delivered in a later turn"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_branch_end_before_submission_deletion_deletes_once() {
    use dim_agent_capabilities::agent_loop::environment_clients::CLIENTS;
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    use dim_agent_runtime::testing::branch_events;
    use dim_agent_types::{BranchSource, EventKind, InputBlock};
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: Arc::new(Notify::new()),
            release_turn: Arc::new(Notify::new()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let (_, session) = server
        .service::<dim_app_server::agents::AgentIndex>()
        .unwrap()
        .session(&id)
        .unwrap();
    let child = session
        .branch(
            ROOT_BRANCH_ID.into(),
            0,
            dim_agent_runtime::BranchOptions {
                prompt: "external opener".into(),
                source: BranchSource::Host {
                    operation_id: "open".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    wait_for_recorded_turns(&state, 1).await;
    let line = session.line(&child).unwrap();
    let timeout = Duration::from_secs(30);
    tokio::time::timeout(timeout, async {
        let marker = format!("<dim-state source=\"{CLIENTS}\">");
        let mut publications = line.publication().watch();
        loop {
            let events = branch_events(&session, &child, ..).await.unwrap();
            if let Some(presence) = events.iter().find(|event| {
                matches!(&event.kind, EventKind::InputMessage(data)
                    if data.blocks.iter().any(|block| matches!(block,
                        InputBlock::Raw { text, .. } if text.starts_with(&marker))))
            }) && events.iter().any(|event| {
                matches!(&event.kind, EventKind::InputApplied(data) if data.input_id == presence.id)
            }) {
                break;
            }
            publications.changed().await.unwrap();
        }
    })
    .await
    .expect("the child applies its client presence before the submission stop race");
    let submission = uuid::Uuid::new_v4().to_string();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id, "branchId": child, "submissionId": submission,
                "mode": "steer", "text": "pending",
            }),
        )
        .await;
    assert_ok(&submitted);
    let input = submitted["result"]["event"]["id"].as_str().unwrap();
    let (arrived, resume) =
        dim_agent_capabilities::agent_loop::testing::hold_external_stop(input.to_owned());
    let mut gate =
        dim_app_server::storage::timeline_testing::hold_publication(&id, &child, "branch/end");
    let target = json!({"sessionId": id, "branchId": child, "submissionId": submission});
    let stop = client.rpc("session.stop", target);
    tokio::pin!(stop);
    tokio::select! {
        result = tokio::time::timeout(timeout, arrived) => result.unwrap().unwrap(),
        reply = &mut stop => panic!("stop returned before reaching the deletion gate: {reply}"),
    }
    let mut closed = dim_agent_capabilities::timeline_tree::testing::hold_end_record(&id, &child);
    let ending = tokio::spawn(async move {
        session
            .end_branch(
                &child,
                BranchSource::Host {
                    operation_id: "end".into(),
                },
            )
            .await
    });
    tokio::time::timeout(timeout, gate.arrived()).await.unwrap();
    let through = line.timeline().committed();
    resume.send(()).unwrap();
    let reply = tokio::time::timeout(timeout, stop).await.unwrap();
    assert_eq!(
        reply["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{reply}"
    );
    assert_eq!(line.timeline().committed(), through);
    gate.release();
    tokio::time::timeout(timeout, closed.arrived())
        .await
        .unwrap();
    closed.release();
    tokio::time::timeout(timeout, ending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let events = dim_agent_runtime::testing::timeline_events(
        line.timeline(),
        dim_agent_runtime::TimelineQueryScope::Branch,
        ..,
    )
    .await
    .unwrap();
    let deletions = events.iter().filter(
        |event| matches!(&event.kind, EventKind::InputDeleted(data) if data.input_id == input),
    );
    assert_eq!(deletions.count(), 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_stopped_unstarted_steer_does_not_run_after_reload_or_reopen() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: Arc::new(Notify::new()),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "queue",
                    "text": "request A",
                }),
            )
            .await,
    );
    wait_for_recorded_turns(&state, 1).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "steer",
                    "submissionId": sub_b,
                    "text": "EXTERNAL_STOPPED_B",
                }),
            )
            .await,
    );
    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub_b}),
        )
        .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );
    release_turn.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);

    reload_external_runner(&server).await;
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    assert_eq!(
        state.recorded_turns.lock().unwrap().len(),
        1,
        "stopped external steer B must not start after branch reload"
    );

    server.unload_idle_sessions().await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "append",
                    "text": "append note after reopen",
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    assert_eq!(
        state.recorded_turns.lock().unwrap().len(),
        1,
        "stopped external steer B must not start after unload and reopen"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": ROOT_BRANCH_ID,
                    "mode": "queue",
                    "text": "EXTERNAL_FOLLOWUP_C",
                }),
            )
            .await,
    );
    wait_for_recorded_turns(&state, 2).await;
    release_turn.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": id, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 2);
    assert!(turn_input_text(&turns[1]).contains("EXTERNAL_FOLLOWUP_C"));
    assert!(
        !turn_input_text(&turns[1]).contains("EXTERNAL_STOPPED_B"),
        "deleted external steer B must not be delivered in a later turn"
    );

    let exported = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&exported);
    let imported = client
        .rpc(
            "session.import",
            json!({
                "archive": exported["result"]["archive"],
                "cwd": dir.path(),
            }),
        )
        .await;
    assert_ok(&imported);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_queue_runs_once_after_the_intervening_steer_is_stopped() {
    external_input_after_stop(InputAtStop::Queued).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_steer_follows_next_turn_after_stop() {
    external_input_after_stop(InputAtStop::Released { reopen: false }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_steer_follows_next_turn_after_reopen() {
    external_input_after_stop(InputAtStop::Released { reopen: true }).await;
}

enum InputAtStop {
    Queued,
    Released { reopen: bool },
}

async fn external_input_after_stop(input_at_stop: InputAtStop) {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let branch = json!({"sessionId": id, "branchId": ROOT_BRANCH_ID});
    let submit = |text: &str, mode: &str| {
        json!({
            "sessionId": id,
            "branchId": ROOT_BRANCH_ID,
            "text": text,
            "mode": mode,
        })
    };
    let first = turn_started.notified();
    tokio::pin!(first);
    first.as_mut().enable();
    assert_ok(&client.rpc("session.submit", submit("first", "queue")).await);
    tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .unwrap();
    let released = matches!(input_at_stop, InputAtStop::Released { .. });
    let mode = if released { "steer" } else { "queue" };
    let b = client.rpc("session.submit", submit("input B", mode)).await;
    assert_ok(&b);
    let input = b["result"]["event"]["id"].as_str().unwrap();
    let applied = if released {
        input.to_owned()
    } else {
        let s = client
            .rpc("session.submit", submit("steer S", "steer"))
            .await;
        assert_ok(&s);
        s["result"]["event"]["id"].as_str().unwrap().to_owned()
    };
    client
        .next_notice(|notice| {
            let event = &notice["params"]["event"];
            notice["method"] == "session.event"
                && event["type"] == "input"
                && event["name"] == "applied"
                && event["data"]["input_id"] == applied
        })
        .await;
    if !released {
        let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
            &id,
            ROOT_BRANCH_ID,
            "turn/end",
        );
        release_turn.notify_one();
        tokio::time::timeout(Duration::from_secs(30), gate.arrived())
            .await
            .unwrap();
        let steering = turn_started.notified();
        tokio::pin!(steering);
        steering.as_mut().enable();
        gate.release();
        tokio::time::timeout(Duration::from_secs(30), steering)
            .await
            .unwrap();
        let turns = state.recorded_turns.lock().unwrap().clone();
        assert_eq!(turns.len(), 2);
        assert!(turn_input_text(&turns[1]).contains("steer S"));
        assert!(!turn_input_text(&turns[1]).contains("input B"));
    }
    let pending = client.rpc("session.input.pending", branch.clone()).await;
    assert_ok(&pending);
    assert!(
        pending["result"]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["inputId"] == input && entry["applied"] == released),
        "{pending}"
    );

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "done".into(),
        resume_token: None,
    });
    assert_ok(&client.rpc("session.stop", branch.clone()).await);
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    if released {
        assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
    } else {
        let turns = state.recorded_turns.lock().unwrap().clone();
        assert_eq!(turns.len(), 3);
        assert_eq!(turn_input_text(&turns[2]).matches("input B").count(), 1);
    }
    if let InputAtStop::Released { reopen: true } = input_at_stop {
        reload_external_runner(&server).await;
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
        drop(client);
        unload_external_session(&server, &id).await;
        client = RpcClient::connect_local(&server).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
    }
    submit_and_wait_turn_end(&mut client, &id, "followup C").await;
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), if released { 2 } else { 4 });
    let text = turn_input_text(turns.last().unwrap());
    assert_eq!(
        text.matches("input B").count(),
        usize::from(released),
        "{text}"
    );
    assert_eq!(text.matches("followup C").count(), 1, "{text}");
    let pending = client.rpc("session.input.pending", branch).await;
    assert_ok(&pending);
    assert!(
        pending["result"]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["inputId"] != input)
    );
    assert_ok(&client.rpc("session.export", json!({"sessionId": id})).await);
    server.shutdown();
    server.join().await.unwrap();
}

async fn unload_external_session(server: &RunningServer, id: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while server.has_session_slot(id) {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("idle session unloads");
}

struct FailAfterRunner {
    agent_loop: Key<dim_agent_capabilities::agent_loop::AgentLoop>,
    armed: Arc<AtomicBool>,
}

impl DynPlugin for FailAfterRunner {
    fn name(&self) -> &str {
        "FailAfterRunner"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.agent_loop.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            ctx.require_at(&self.agent_loop)?;
            if self.armed.swap(false, Ordering::SeqCst) {
                return Err(
                    rutis::host::ErrorKind::PluginFailed("failed after runner".into()).into(),
                );
            }
            Ok(Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_queue_after_stop_drives_a_reopened_session() {
    reopen_released_queue(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_queue_survives_failed_session_restore() {
    reopen_released_queue(true).await;
}

async fn reopen_released_queue(fail_first: bool) {
    use dim_agent_runtime::{Timeline, TimelineKey, TimelineStore};
    use dim_agent_types::{
        EventKind, InputAppliedData, InputMessageData, InputMode, InputWithdrawData,
        InterruptScope, StopInterruptData,
    };
    use dim_app_server::storage::SessionStore;

    let fail = Arc::new(AtomicBool::new(false));
    let armed = fail.clone();
    let feature = Feature::new("FailAfterRunner").branch("FailAfterRunner", move |names| {
        Ok(Box::new(FailAfterRunner {
            agent_loop: names.key()?,
            armed: armed.clone(),
        }))
    });
    let (dir, server) = start_server_with(false, Some(feature)).await;
    let mut client = RpcClient::connect_local(&server).await;
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::SimpleText {
            text: "done".into(),
            resume_token: None,
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    drop(client);
    unload_external_session(&server, &id).await;
    let key = TimelineKey {
        session_id: id.clone(),
        branch_id: ROOT_BRANCH_ID.into(),
    };
    let store = server.service::<SessionStore>().unwrap().timeline_store();
    let timeline = Timeline::restore(Ctx::root().unwrap(), key.clone(), vec![], store.clone())
        .await
        .unwrap();
    let message = |text: &str| {
        timeline
            .append(
                EventKind::InputMessage(InputMessageData::text(text, Some(InputMode::Queue)))
                    .into(),
            )
            .unwrap()
            .id
            .clone()
    };
    let release = |input_id| {
        EventKind::InputApplied(InputAppliedData {
            input_id,
            mode: Some(InputMode::Queue),
        })
    };
    let before = message("before stop");
    for kind in [
        EventKind::InputWithdraw(InputWithdrawData {
            input_id: before.clone(),
            reason: None,
            steer: None,
        }),
        release(before),
        EventKind::StopInterrupt(StopInterruptData {
            reason: "stop".into(),
            scope: InterruptScope::Turn,
        }),
    ] {
        timeline.append(kind.into()).unwrap();
    }
    timeline
        .append(release(message("after stop")).into())
        .unwrap();
    dim_agent_runtime::core::close_timeline(&timeline)
        .await
        .unwrap();
    drop(timeline);

    let mut client = RpcClient::connect_local(&server).await;
    if fail_first {
        fail.store(true, Ordering::SeqCst);
        let failed = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(failed.get("error").is_some(), "{failed}");
        assert!(!fail.load(Ordering::SeqCst));
        assert!(state.recorded_turns.lock().unwrap().is_empty());
        let head = store.head(&key).await.unwrap();
        let events = dim_agent_runtime::testing::store_events(store.as_ref(), &key, 1..=head)
            .await
            .unwrap();
        assert!(
            !events.iter().any(|event| matches!(
                event.kind,
                EventKind::TurnStart(_) | EventKind::InputConsumed(_)
            )),
            "failed restore must not claim released inputs"
        );
    }
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let branch = json!({"sessionId": id, "branchId": ROOT_BRANCH_ID});
    assert_ok(&client.rpc("session.idle", branch).await);
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 1);
    let text = turn_input_text(&turns[0]);
    assert_eq!(text.matches("before stop").count(), 1, "{text}");
    assert_eq!(text.matches("after stop").count(), 1, "{text}");
    assert_ok(&client.rpc("session.export", json!({"sessionId": id})).await);
    server.shutdown();
    server.join().await.unwrap();
}

async fn reload_external_runner(server: &RunningServer) {
    let runner_id = server
        .root()
        .diagnostics()
        .plugins
        .iter()
        .find(|part| part.name == "ExternalProxyBranchRunner")
        .unwrap()
        .id;
    tokio::time::timeout(
        Duration::from_secs(30),
        server.root().view(runner_id).unwrap().restart(),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_queue_starts_once_on_runner_reload() {
    reload_during_queue_release(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_released_queue_stop_during_runner_rebuild_prevents_start() {
    reload_during_queue_release(true).await;
}

async fn reload_during_queue_release(stop_during_rebuild: bool) {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let branch = json!({"sessionId": id, "branchId": ROOT_BRANCH_ID});
    let submit =
        |text: &str| json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"text":text,"mode":"queue"});
    let first = turn_started.notified();
    tokio::pin!(first);
    first.as_mut().enable();
    assert_ok(&client.rpc("session.submit", submit("first")).await);
    tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .unwrap();
    let queued = client.rpc("session.submit", submit("queued C")).await;
    assert_ok(&queued);
    let input_id = queued["result"]["event"]["id"].as_str().unwrap();
    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "done".into(),
        resume_token: None,
    });
    let mut gate = dim_app_server::storage::timeline_testing::hold_input_applied(
        &id,
        ROOT_BRANCH_ID,
        input_id,
    );
    release_turn.notify_one();
    tokio::time::timeout(Duration::from_secs(30), gate.arrived())
        .await
        .unwrap();
    if stop_during_rebuild {
        let (_, session) = server
            .service::<dim_app_server::agents::AgentIndex>()
            .unwrap()
            .session(&id)
            .unwrap();
        let line = session.line(ROOT_BRANCH_ID).unwrap();
        let mut start = dim_agent_capabilities::prompt::testing::hold_turn_start(&id);
        let interrupt = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(30), start.arrived())
                .await
                .unwrap();
            dim_agent_runtime::core::try_interrupt_turn(line.timeline(), "stop during recovery")
                .unwrap()
                .expect("interrupt committed");
            start.release();
        });
        reload_external_runner(&server).await;
        interrupt.await.unwrap();
    } else {
        reload_external_runner(&server).await;
    }
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
    gate.release();
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    if stop_during_rebuild {
        assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);
        submit_and_wait_turn_end(&mut client, &id, "followup D").await;
    }
    let turns = state.recorded_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 2);
    assert!(!turn_input_text(&turns[0]).contains("queued C"));
    assert_eq!(turn_input_text(&turns[1]).matches("queued C").count(), 1);
    assert_eq!(
        turn_input_text(&turns[1]).contains("followup D"),
        stop_during_rebuild
    );
    reload_external_runner(&server).await;
    assert_ok(&client.rpc("session.idle", branch).await);
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 2);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_respects_an_undispatched_external_branch_stop() {
    complete_before_stop_dispatch(false).await;
}

async fn complete_before_stop_dispatch(named: bool) {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut stopper = RpcClient::connect_local(&server).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let submit =
        |text: &str| json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"text":text,"mode":"queue"});
    let first = turn_started.notified();
    tokio::pin!(first);
    first.as_mut().enable();
    assert_ok(&client.rpc("session.submit", submit("first")).await);
    tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .unwrap();
    let turn_id = state.recorded_turns.lock().unwrap()[0].turn_id.clone();
    let (_, session) = server
        .service::<dim_app_server::agents::AgentIndex>()
        .unwrap()
        .session(&id)
        .unwrap();
    let line = session.line(ROOT_BRANCH_ID).unwrap();
    let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
        &id,
        ROOT_BRANCH_ID,
        "stop/interrupt",
    );
    let mut target = json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"reason":"first stop"});
    if named {
        target["turnId"] = json!(turn_id);
    }
    let pending = tokio::spawn(async move { stopper.rpc("session.stop", target).await });
    tokio::time::timeout(Duration::from_secs(30), gate.arrived())
        .await
        .unwrap();
    if !named {
        let repeated = client
            .rpc_timeout(
                "session.stop",
                json!({"sessionId":id,"branchId":ROOT_BRANCH_ID,"turnId":turn_id,"reason":"late"}),
                Duration::from_secs(30),
            )
            .await
            .expect("a duplicate must return before publication");
        assert_eq!(repeated["result"], json!({"stopped":false}));
    }
    release_turn.notify_one();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let held =
                dim_agent_runtime::TimelineReadSegment::from_timeline(line.timeline(), None, true)
                    .unwrap();
            if held.tail.iter().any(|event| {
                matches!(
                    &event.kind, dim_agent_types::EventKind::TurnEnd(end) if end.turn_id == turn_id
                )
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the driver completed before the interrupt could be dispatched");
    gate.release();
    let reply = pending.await.unwrap();
    let sequence = reply["result"]["sequence"].as_u64().unwrap();
    if named {
        assert_eq!(reply["result"], json!({"stopped":true,"sequence":sequence}));
    } else {
        assert_eq!(reply["result"], json!({"sequence":sequence}));
    }
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":ROOT_BRANCH_ID}),
        )
        .await;
    let events = history["result"]["events"].as_array().unwrap();
    assert_eq!(events.iter().filter(|e| e["type"] == "stop").count(), 1);
    let end = events
        .iter()
        .find(|e| e["type"] == "turn" && e["name"] == "end")
        .unwrap();
    assert_eq!(end["data"]["turn_id"], turn_id);
    assert_eq!(end["data"]["status"], "cancelled", "{end}");
    assert_eq!(end["data"]["reason"], "first stop");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_unblocks_promptly_waits_for_driver_cleanup_and_allows_next_turn() {
    check_driver_cleanup(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_stop_waits_for_driver_cleanup_and_skips_an_already_stopping_turn() {
    check_driver_cleanup(true).await;
}

async fn check_driver_cleanup(named: bool) {
    let (dir, server) = start_server(true).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut observer = RpcClient::connect_local(&server).await;

    let cleanup_started = Arc::new(Notify::new());
    let release_cleanup = Arc::new(Notify::new());
    let approval_unblocked = Arc::new(AtomicBool::new(false));
    let cleaned_up = Arc::new(AtomicBool::new(false));

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::DelayedCleanupOnApprovalCancel {
            cleanup_started: cleanup_started.clone(),
            release_cleanup: release_cleanup.clone(),
            approval_unblocked: approval_unblocked.clone(),
            cleaned_up: cleaned_up.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;

    let cleanup_notified = cleanup_started.notified();
    tokio::pin!(cleanup_notified);
    cleanup_notified.as_mut().enable();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "task awaiting approval"
                }),
            )
            .await,
    );
    let _approval_req = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;

    let mut stopper = RpcClient::connect_local(&server).await;
    let cancelled_turn_id = state.recorded_turns.lock().unwrap()[0].turn_id.clone();
    let mut target = json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID });
    if named {
        assert_ok(
            &stopper
                .rpc("session.attach", json!({"sessionId":session_id}))
                .await,
        );
        target["turnId"] = json!(cancelled_turn_id);
    }
    let stop_task = tokio::spawn(async move {
        let reply = stopper.rpc("session.stop", target).await;
        (stopper, reply)
    });

    let approval_cancelled = client
        .next_notice(|notice| notice["method"] == "approval.cancelled")
        .await;
    assert_eq!(approval_cancelled["method"], "approval.cancelled");
    tokio::time::timeout(Duration::from_secs(5), cleanup_notified)
        .await
        .expect("driver entered cleanup promptly after cancel");
    assert!(approval_unblocked.load(Ordering::SeqCst));
    assert!(!cleaned_up.load(Ordering::SeqCst));
    assert!(
        !stop_task.is_finished(),
        "session.stop must not settle before driver cleanup completes"
    );

    if named {
        let repeated = observer
            .rpc(
                "session.stop",
                json!({
                    "sessionId":session_id,"branchId":ROOT_BRANCH_ID,"turnId":cancelled_turn_id
                }),
            )
            .await;
        assert_eq!(repeated["result"], json!({"stopped":false}), "{repeated}");
    }
    let late_during_cleanup: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: cancelled_turn_id.clone(),
            events: vec![ExternalStepFact::Text {
                delta: "late during cleanup".into(),
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&late_during_cleanup.unwrap_err()).code(),
        "turn_inactive"
    );

    let early_idle = observer
        .rpc_timeout(
            "session.idle",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            Duration::from_millis(150),
        )
        .await;
    assert!(
        early_idle.is_none(),
        "session.idle must NOT settle before driver cleanup finishes: {early_idle:?}"
    );

    let early_history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&early_history);
    let early_turn_ends = early_history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .count();
    assert_eq!(
        early_turn_ends, 0,
        "cancelled turn/end must NOT be published before cleanup finishes"
    );

    release_cleanup.notify_waiters();
    let (mut stopper, stop_reply) = stop_task.await.expect("stop task join");
    assert_ok(&stop_reply);
    if named {
        assert_eq!(stop_reply["result"]["stopped"], true);
        let notices: Vec<_> = stopper
            .notices
            .iter()
            .filter(|n| n["method"] == "session.event")
            .map(|n| &n["params"]["event"])
            .filter(|e| {
                (e["type"] == "stop" && e["name"] == "interrupt")
                    || (e["type"] == "turn"
                        && e["name"] == "end"
                        && e["data"]["turn_id"] == cancelled_turn_id)
            })
            .collect();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0]["name"], "interrupt");
        assert_eq!(notices[1]["name"], "end");
        assert!(
            notices[0]["sequence"].as_u64().unwrap() < notices[1]["sequence"].as_u64().unwrap()
        );
        assert!(
            notices[1]["sequence"].as_u64().unwrap()
                <= stop_reply["result"]["sequence"].as_u64().unwrap()
        );
    }

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert!(cleaned_up.load(Ordering::SeqCst));

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let turn_ends: Vec<&Value> = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .collect();
    assert_eq!(turn_ends.len(), 1, "must publish exactly one turn/end");
    assert_eq!(turn_ends[0]["data"]["status"], "cancelled");

    let late_after_end: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: cancelled_turn_id,
            events: vec![ExternalStepFact::Text {
                delta: "late after end".into(),
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&late_after_end.unwrap_err()).code(),
        "turn_inactive"
    );

    let q_cleanup_started = Arc::new(Notify::new());
    let q_release_cleanup = Arc::new(Notify::new());
    let q_unblocked = Arc::new(AtomicBool::new(false));
    let q_cleaned_up = Arc::new(AtomicBool::new(false));
    state.set_behavior(MockTurnBehavior::DelayedCleanupOnQuestionCancel {
        cleanup_started: q_cleanup_started.clone(),
        release_cleanup: q_release_cleanup.clone(),
        question_unblocked: q_unblocked.clone(),
        cleaned_up: q_cleaned_up.clone(),
    });
    let q_cleanup_notified = q_cleanup_started.notified();
    tokio::pin!(q_cleanup_notified);
    q_cleanup_notified.as_mut().enable();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "task awaiting question"
                }),
            )
            .await,
    );
    let _asked = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["event"]["type"] == "step"
                && notice["params"]["event"]["name"] == "tool-call"
                && notice["params"]["event"]["data"]["calls"][0]["name"] == "ask_user"
        })
        .await;

    let q_stop_session = session_id.clone();
    let q_stop_task = tokio::spawn(async move {
        stopper
            .rpc(
                "session.stop",
                json!({ "sessionId": q_stop_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), q_cleanup_notified)
        .await
        .expect("question unblocked and driver entered cleanup promptly");
    assert!(q_unblocked.load(Ordering::SeqCst));
    assert!(!q_cleaned_up.load(Ordering::SeqCst));
    assert!(
        !q_stop_task.is_finished(),
        "session.stop for question turn must wait for cleanup"
    );

    let q_history_early = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&q_history_early);
    assert_eq!(
        q_history_early["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|ev| ev["type"] == "turn" && ev["name"] == "end")
            .count(),
        1,
        "second cancelled turn/end must not appear before cleanup completes"
    );

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "subsequent turn succeeded".into(),
        resume_token: None,
    });
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "next turn queued during cleanup"
                }),
            )
            .await,
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        state.recorded_turns.lock().unwrap().len(),
        2,
        "session must not be reused while driver cleanup is still held"
    );
    assert!(
        !q_stop_task.is_finished(),
        "session.stop must remain blocked while driver cleanup is held"
    );

    q_release_cleanup.notify_waiters();
    assert_ok(&q_stop_task.await.expect("q stop task join"));
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert!(q_cleaned_up.load(Ordering::SeqCst));
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 3);

    let final_history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&final_history);
    let final_ends: Vec<&Value> = final_history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .collect();
    assert_eq!(final_ends.len(), 3);
    assert_eq!(final_ends[0]["data"]["status"], "cancelled");
    assert_eq!(final_ends[1]["data"]["status"], "cancelled");
    assert_eq!(final_ends[2]["data"]["status"], "completed");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn driver_returning_with_outstanding_prompts_releases_prompts_and_drains_before_settling() {
    let (dir, server) = start_server(true).await;
    let mut client = RpcClient::connect_local(&server).await;

    let allow_approval_return = Arc::new(Notify::new());
    let approval_prompt_done = Arc::new(Notify::new());
    let approval_prompt_error = Arc::new(Mutex::new(None::<String>));
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::ReturnEarlyWithOutstandingApproval {
            allow_return: allow_approval_return.clone(),
            prompt_done: approval_prompt_done.clone(),
            prompt_error_code: approval_prompt_error.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let approval_done_wait = approval_prompt_done.notified();
    tokio::pin!(approval_done_wait);
    approval_done_wait.as_mut().enable();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "return while approval is pending"
                }),
            )
            .await,
    );
    let _approval_req = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;
    allow_approval_return.notify_waiters();

    let approval_cancelled = client
        .next_notice(|notice| notice["method"] == "approval.cancelled")
        .await;
    assert_eq!(approval_cancelled["method"], "approval.cancelled");
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(5), approval_done_wait)
        .await
        .expect("approval callback completed after driver returned");
    assert_eq!(
        approval_prompt_error.lock().unwrap().as_deref(),
        Some("turn_inactive")
    );

    let allow_question_return = Arc::new(Notify::new());
    let question_prompt_done = Arc::new(Notify::new());
    let question_prompt_error = Arc::new(Mutex::new(None::<String>));
    state.set_behavior(MockTurnBehavior::ReturnEarlyWithOutstandingQuestion {
        allow_return: allow_question_return.clone(),
        prompt_done: question_prompt_done.clone(),
        prompt_error_code: question_prompt_error.clone(),
    });
    let question_done_wait = question_prompt_done.notified();
    tokio::pin!(question_done_wait);
    question_done_wait.as_mut().enable();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "return while question is pending"
                }),
            )
            .await,
    );
    let _asked = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["event"]["type"] == "step"
                && notice["params"]["event"]["name"] == "tool-call"
                && notice["params"]["event"]["data"]["calls"][0]["name"] == "ask_user"
        })
        .await;
    allow_question_return.notify_waiters();

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(5), question_done_wait)
        .await
        .expect("question callback completed after driver returned");
    assert_eq!(
        question_prompt_error.lock().unwrap().as_deref(),
        Some("turn_inactive")
    );

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "clean follow-up turn".into(),
        resume_token: None,
    });
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "follow-up after early prompt returns"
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

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    let turn_ends: Vec<&Value> = events
        .iter()
        .filter(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .collect();
    assert_eq!(turn_ends.len(), 3);
    assert!(
        turn_ends
            .iter()
            .all(|ev| ev["data"]["status"] == "completed")
    );
    let ask_results: Vec<&Value> = events
        .iter()
        .filter(|ev| ev["type"] == "step" && ev["name"] == "tool-result")
        .collect();
    assert_eq!(ask_results.len(), 1);
    assert_eq!(
        ask_results[0]["data"]["results"][0]["result"]["isError"],
        true
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_unload_during_held_cleanup_settles_single_failed_terminal() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let cleanup_started = Arc::new(Notify::new());
    let release_cleanup = Arc::new(Notify::new());
    let approval_unblocked = Arc::new(AtomicBool::new(false));
    let cleaned_up = Arc::new(AtomicBool::new(false));
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::DelayedCleanupOnApprovalCancel {
            cleanup_started: cleanup_started.clone(),
            release_cleanup: release_cleanup.clone(),
            approval_unblocked: approval_unblocked.clone(),
            cleaned_up: cleaned_up.clone(),
        },
    );
    let plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state,
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let cleanup_notified = cleanup_started.notified();
    tokio::pin!(cleanup_notified);
    cleanup_notified.as_mut().enable();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "stop then crash during cleanup"
                }),
            )
            .await,
    );
    let _approval_req = client
        .next_notice(|notice| notice["method"] == "approval.request")
        .await;

    let mut stopper = RpcClient::connect_local(&server).await;
    let stop_session = session_id.clone();
    let stop_task = tokio::spawn(async move {
        stopper
            .rpc(
                "session.stop",
                json!({ "sessionId": stop_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), cleanup_notified)
        .await
        .expect("driver entered cleanup");
    assert!(approval_unblocked.load(Ordering::SeqCst));
    assert!(!cleaned_up.load(Ordering::SeqCst));

    plugin
        .dispose()
        .await
        .expect("simulate driver disconnect during cleanup");

    let turn_end = client
        .next_notice(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["sessionId"] == session_id
                && notice["params"]["event"]["type"] == "turn"
                && notice["params"]["event"]["name"] == "end"
        })
        .await;
    assert_eq!(turn_end["params"]["event"]["data"]["status"], "failed");

    let stop_reply = tokio::time::timeout(Duration::from_secs(5), stop_task)
        .await
        .expect("session.stop settled after driver unload")
        .expect("stop task join");
    if stop_reply.get("result").is_none() {
        assert_eq!(app_error(&stop_reply), "session_closed");
    }

    release_cleanup.notify_waiters();
    wait_for_agent(&mut client, "external:mock", false).await;
    let extra_turn_ends = client
        .notices
        .iter()
        .filter(|notice| {
            notice["method"] == "session.event"
                && notice["params"]["sessionId"] == session_id
                && notice["params"]["event"]["type"] == "turn"
                && notice["params"]["event"]["name"] == "end"
        })
        .count();
    assert_eq!(extra_turn_ends, 0, "must publish only one failed turn/end");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_unload_mid_turn_settles_failed_cancels_approval_and_leaves_native_healthy() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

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
async fn replacement_driver_stays_independent_across_delayed_old_cleanup_and_stale_describe() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state_v1 = MockDriverState::with_options(
        "mock",
        "Mock Driver v1",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v1".into(),
            resume_token: Some("tok-v1".into()),
        },
    );
    let plugin_v1 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v1.clone(),
    });
    wait_for_agent_display_name(&mut client, "external:mock", "Mock Driver v1").await;

    let session_v1 = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_v1,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run on v1"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_v1, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let retired_ext_session_id = state_v1.recorded_turns.lock().unwrap()[0]
        .session_id
        .clone();

    let unload_hold = server
        .hold_next_external_driver_unload()
        .expect("external driver unload hold");
    let hold_reached = unload_hold.reached.notified();
    tokio::pin!(hold_reached);
    hold_reached.as_mut().enable();

    plugin_v1.dispose().await.expect("dispose v1");
    tokio::time::timeout(Duration::from_secs(5), hold_reached)
        .await
        .expect("v1 unload cleanup paused at hold");

    let state_v2 = MockDriverState::with_options(
        "mock",
        "Mock Driver v2",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v2".into(),
            resume_token: Some("tok-v2".into()),
        },
    );
    let plugin_v2 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v2.clone(),
    });
    wait_for_agent_display_name(&mut client, "external:mock", "Mock Driver v2").await;

    let session_v2 = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_v2,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run on v2 before v1 cleanup finishes"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_v2, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    unload_hold.release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let current = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agentId"] == "external:mock")
        .expect("v2 must remain registered after delayed v1 cleanup finishes");
    assert_eq!(current["name"], "Mock Driver v2");

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_v2,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "run on v2 after v1 cleanup finishes"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_v2, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let v2_closes = state_v2.recorded_closes.lock().unwrap().clone();
    assert!(
        !v2_closes.contains(&retired_ext_session_id),
        "replacement driver v2 must never receive retired sessionClose {retired_ext_session_id}; got {v2_closes:?}"
    );
    let v2_turns = state_v2.recorded_turns.lock().unwrap().clone();
    assert_eq!(v2_turns.len(), 2);
    assert!(
        v2_turns
            .iter()
            .all(|turn| turn.session_id != retired_ext_session_id),
        "replacement driver v2 must never receive retired session's turnRun calls"
    );

    plugin_v2.dispose().await.expect("dispose v2");
    wait_for_agent(&mut client, "external:mock", false).await;

    let describe_started = Arc::new(Notify::new());
    let describe_release = Arc::new(Notify::new());
    let state_v3 = MockDriverState::with_options(
        "mock",
        "Mock Driver v3",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v3".into(),
            resume_token: None,
        },
    );
    state_v3.hold_describe(describe_started.clone(), describe_release.clone());
    let started_wait = describe_started.notified();
    tokio::pin!(started_wait);
    started_wait.as_mut().enable();
    let plugin_v3 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v3.clone(),
    });
    tokio::time::timeout(Duration::from_secs(5), started_wait)
        .await
        .expect("v3 describe started");
    plugin_v3.dispose().await.expect("dispose v3 mid-describe");

    let state_v4 = MockDriverState::with_options(
        "mock",
        "Mock Driver v4",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v4".into(),
            resume_token: None,
        },
    );
    let _plugin_v4 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v4.clone(),
    });
    wait_for_agent_display_name(&mut client, "external:mock", "Mock Driver v4").await;

    describe_release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let current = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agentId"] == "external:mock")
        .expect("v4 must remain registered after stale v3 describe finishes");
    assert_eq!(current["name"], "Mock Driver v4");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_registration_paused_before_publication_does_not_overwrite_replacement() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let publish_hold = server
        .hold_next_external_driver_publish()
        .expect("external driver publish hold");
    let hold_reached = publish_hold.reached.notified();
    tokio::pin!(hold_reached);
    hold_reached.as_mut().enable();

    let state_v1 = MockDriverState::with_options(
        "mock",
        "Mock Driver v1",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v1".into(),
            resume_token: None,
        },
    );
    let plugin_v1 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v1.clone(),
    });
    tokio::time::timeout(Duration::from_secs(5), hold_reached)
        .await
        .expect("v1 registration paused right before publication");

    plugin_v1
        .dispose()
        .await
        .expect("dispose v1 before publish");

    let state_v2 = MockDriverState::with_options(
        "mock",
        "Mock Driver v2",
        true,
        MockTurnBehavior::SimpleText {
            text: "from v2".into(),
            resume_token: None,
        },
    );
    let _plugin_v2 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state_v2.clone(),
    });
    wait_for_agent_display_name(&mut client, "external:mock", "Mock Driver v2").await;

    publish_hold.release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let current = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["agentId"] == "external:mock")
        .expect("v2 must remain listed after stale v1 resumes publication");
    assert_eq!(current["name"], "Mock Driver v2");

    let probe = client
        .rpc("agent.driver.probe", json!({ "agentId": "external:mock" }))
        .await;
    assert_ok(&probe);
    assert_eq!(state_v2.probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state_v1.probe_calls.load(Ordering::SeqCst), 0);

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "serve turn on replacement"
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
    assert_eq!(state_v2.recorded_turns.lock().unwrap().len(), 1);
    assert!(state_v1.recorded_turns.lock().unwrap().is_empty());

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let texts: Vec<&str> = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|ev| ev["type"] == "step" && ev["name"] == "text")
        .filter_map(|ev| ev["data"]["delta"].as_str())
        .collect();
    assert_eq!(texts, vec!["from v2"]);

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_create_and_session_fork_preserve_history_at_cut_and_reject_unsupported_drivers() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::RecordChoiceWithTool {
            call_id: "lookup-a".into(),
            choice: "A".into(),
            tool_output: "tool-result-A".into(),
            summary_text: "Confirmed choice A".into(),
            resume_token: Some("tok-choice-A".into()),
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
                    "text": "Select Choice A"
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
    assert_eq!(state.tool_executions.load(Ordering::SeqCst), 1);

    let history_at_a = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history_at_a);
    let cut_at = history_at_a["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|ev| ev["type"] == "turn" && ev["name"] == "end")
        .expect("turn 1 end")["sequence"]
        .as_u64()
        .unwrap();

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "Switched to Choice B".into(),
        resume_token: Some("tok-choice-B".into()),
    });
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "Actually switch to Choice B"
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
    assert_eq!(state.tool_executions.load(Ordering::SeqCst), 1);

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "Child branch reply".into(),
        resume_token: Some("tok-branch-1".into()),
    });
    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": session_id,
                "parentBranchId": ROOT_BRANCH_ID,
                "at": cut_at,
                "prompt": "Continue on child branch",
                "title": "alt-from-A"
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

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "Forked session reply".into(),
        resume_token: Some("tok-fork-1".into()),
    });
    let destination = dir.path().join("checkout");
    std::fs::create_dir(&destination).unwrap();
    let forked = client
        .rpc(
            "session.fork",
            json!({
                "sessionId": session_id,
                "cwd": destination,
                "at": cut_at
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
                    "text": "Continue on forked session"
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

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "Parent continues with B".into(),
        resume_token: Some("tok-choice-B2".into()),
    });
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "Parent follow-up"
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
        state.tool_executions.load(Ordering::SeqCst),
        1,
        "branch_create and session.fork must inherit prior tool results without re-executing tools"
    );

    let turns = state.recorded_turns.lock().unwrap().clone();
    let raw_turns = state.recorded_raw_turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 5);
    let root_turn_a = &turns[0];
    let alt_turn = &turns[2];
    let fork_turn = &turns[3];
    assert!(std::path::Path::new(&fork_turn.execution.cwd).ends_with("checkout"));
    assert_eq!(root_turn_a.execution.cwd, turns[4].execution.cwd);
    let parent_followup = &turns[4];

    for (label, turn, raw) in [
        ("child branch", alt_turn, &raw_turns[2]),
        ("forked session", fork_turn, &raw_turns[3]),
    ] {
        assert_ne!(
            turn.session_id, root_turn_a.session_id,
            "{label} must allocate a fresh external sessionId"
        );
        assert_eq!(
            turn.resume_token, None,
            "{label} first turn must have resumeToken = None"
        );
        let serialized = raw.to_string();
        assert!(
            !serialized.contains("branchId") && !serialized.contains("branch_id"),
            "{label} wire request must never leak branchId: {serialized}"
        );
        assert!(
            turn.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::User
                    && msg.parts.iter().any(|part| {
                        matches!(part, ExternalHistoryPart::Text { text } if text.contains("Select Choice A"))
                    })
            }),
            "{label} must inherit Choice A input: {:?}",
            turn.prior_history
        );
        assert!(
            turn.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::Assistant
                    && msg.parts.iter().any(|part| {
                        matches!(
                            part,
                            ExternalHistoryPart::ToolUse { call_id, name, .. }
                                if call_id == "lookup-a" && name == "lookup"
                        )
                    })
            }),
            "{label} must inherit prior tool_use: {:?}",
            turn.prior_history
        );
        assert!(
            turn.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::ToolResult
                    && msg.parts.iter().any(|part| {
                        matches!(
                            part,
                            ExternalHistoryPart::ToolResult {
                                call_id,
                                content: ToolContent::Text(text),
                                ..
                            } if call_id == "lookup-a" && text == "tool-result-A"
                        )
                    })
            }),
            "{label} must inherit prior tool_result: {:?}",
            turn.prior_history
        );
        let history_json = serde_json::to_string(&turn.prior_history).unwrap();
        assert!(
            !history_json.contains("Choice B"),
            "{label} must NOT inherit post-cut Choice B: {history_json}"
        );
    }

    assert_eq!(
        parent_followup.session_id, root_turn_a.session_id,
        "parent must retain its original external sessionId"
    );
    assert_eq!(
        parent_followup.resume_token.as_deref(),
        Some("tok-choice-B"),
        "parent must continue independently with Choice B resumeToken"
    );
    assert!(
        parent_followup.prior_history.is_empty(),
        "continuing parent turn must not re-send priorHistory"
    );

    let no_history_state = MockDriverState::with_options(
        "no-history",
        "No History Driver",
        false,
        MockTurnBehavior::SimpleText {
            text: "ok".into(),
            resume_token: None,
        },
    );
    let _no_history_plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@no-history".into(),
        state: no_history_state,
    });
    wait_for_agent(&mut client, "external:no-history", true).await;

    let nh_session =
        create_attached_session(&mut client, dir.path(), Some("external:no-history")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": nh_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "initial turn"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": nh_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    let nh_history = client
        .rpc(
            "session.history",
            json!({ "sessionId": nh_session, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&nh_history);
    let nh_cut = nh_history["result"]["events"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["sequence"]
        .as_u64()
        .unwrap();

    let rejected_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": nh_session,
                "parentBranchId": ROOT_BRANCH_ID,
                "at": nh_cut,
                "prompt": "must fail",
                "title": "blocked"
            }),
        )
        .await;
    assert_eq!(app_error(&rejected_branch), "unsupported");

    let branches_after = client
        .rpc("session.branches", json!({ "sessionId": nh_session }))
        .await;
    assert_ok(&branches_after);
    assert_eq!(
        branches_after["result"]["branches"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "unsupported branch_create must reject before creating any child branch"
    );

    let rejected_fork = client
        .rpc(
            "session.fork",
            json!({
                "sessionId": nh_session,
                "at": nh_cut
            }),
        )
        .await;
    assert_eq!(app_error(&rejected_fork), "unsupported");

    let second = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": nh_session, "branchId": ROOT_BRANCH_ID, "text": "second question"
            }),
        )
        .await;
    assert_ok(&second);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": nh_session, "branchId": ROOT_BRANCH_ID}),
            )
            .await,
    );
    let edit = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": nh_session, "parentBranchId": ROOT_BRANCH_ID,
                "at": second["result"]["event"]["sequence"],
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": "use the initial turn"
            }),
        )
        .await;
    assert_eq!(app_error(&edit), "unsupported", "{edit}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_event_validation_rejects_invalid_batches_atomically_without_partial_commits() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let session_id = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    let started_wait = turn_started.notified();
    tokio::pin!(started_wait);
    started_wait.as_mut().enable();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "test atomic tool validation"
                }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(5), started_wait)
        .await
        .expect("turn open");
    let turn_id = state.recorded_turns.lock().unwrap()[0].turn_id.clone();

    let completed_before_call: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![
                ExternalStepFact::Text {
                    delta: "partial-text-before-tool-completed".into(),
                },
                ExternalStepFact::ToolCompleted {
                    call_id: "c1".into(),
                    result: ToolResult::text("premature"),
                },
            ],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&completed_before_call.unwrap_err()).code(),
        "invalid_input"
    );

    let result_before_call: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![
                ExternalStepFact::Text {
                    delta: "partial-text-before-tool-result".into(),
                },
                ExternalStepFact::ToolResult {
                    results: vec![ExternalToolCallResult {
                        call_id: "c1".into(),
                        result: ToolResult::text("premature"),
                    }],
                },
            ],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&result_before_call.unwrap_err()).code(),
        "invalid_input"
    );

    let _: CommitBatchReply = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::ToolCall {
                calls: vec![
                    ToolCall {
                        id: "c1".into(),
                        name: "read".into(),
                        input: serde_json::Map::new(),
                    },
                    ToolCall {
                        id: "c2".into(),
                        name: "grep".into(),
                        input: serde_json::Map::new(),
                    },
                ],
            }],
        },),
    )
    .await
    .expect("valid two-call batch");

    let unknown_completed: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![
                ExternalStepFact::ToolCompleted {
                    call_id: "c1".into(),
                    result: ToolResult::text("ok1"),
                },
                ExternalStepFact::ToolCompleted {
                    call_id: "unknown-call".into(),
                    result: ToolResult::text("bad"),
                },
            ],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&unknown_completed.unwrap_err()).code(),
        "invalid_input"
    );

    let text_while_open: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::Text {
                delta: "should-not-open-model-while-tools-open".into(),
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&text_while_open.unwrap_err()).code(),
        "invalid_input"
    );

    let _: CommitBatchReply = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![
                ExternalStepFact::ToolCompleted {
                    call_id: "c1".into(),
                    result: ToolResult::text("ok1"),
                },
                ExternalStepFact::ToolCompleted {
                    call_id: "c2".into(),
                    result: ToolResult::text("ok2"),
                },
            ],
        },),
    )
    .await
    .expect("valid completions after rejected batch left c1 clean");

    let duplicate_completed: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::ToolCompleted {
                call_id: "c1".into(),
                result: ToolResult::text("dup"),
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&duplicate_completed.unwrap_err()).code(),
        "invalid_input"
    );

    let _: CommitBatchReply = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::ToolResult {
                results: vec![
                    ExternalToolCallResult {
                        call_id: "c1".into(),
                        result: ToolResult::text("ok1"),
                    },
                    ExternalToolCallResult {
                        call_id: "c2".into(),
                        result: ToolResult::text("ok2"),
                    },
                ],
            }],
        },),
    )
    .await
    .expect("valid grouped tool result");

    let duplicate_result: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::ToolResult {
                results: vec![ExternalToolCallResult {
                    call_id: "c1".into(),
                    result: ToolResult::text("dup"),
                }],
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&duplicate_result.unwrap_err()).code(),
        "invalid_input"
    );

    let reused_call_id: Result<CommitBatchReply, _> = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::ToolCall {
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    input: serde_json::Map::new(),
                }],
            }],
        },),
    )
    .await;
    assert_eq!(
        ExternalAgentError::from_bridge(&reused_call_id.unwrap_err()).code(),
        "invalid_input"
    );

    let _: CommitBatchReply = call_service(
        server.root(),
        SERVICE_EXTERNAL_TURN_SINK,
        "commitBatch",
        (CommitBatchRequest {
            turn_id: turn_id.clone(),
            events: vec![ExternalStepFact::Text {
                delta: "final valid answer".into(),
            }],
        },),
    )
    .await
    .expect("valid final text");

    let queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id, "branchId": ROOT_BRANCH_ID,
                "text": "queued during the second output", "mode": "queue"
            }),
        )
        .await;
    assert_ok(&queued);
    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "queued turn complete".into(),
        resume_token: None,
    });

    release_turn.notify_waiters();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    let history = client
        .rpc(
            "session.history",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&history);
    let history_text = history.to_string();
    assert!(!history_text.contains("partial-text-before-tool-completed"));
    assert!(!history_text.contains("partial-text-before-tool-result"));
    assert!(!history_text.contains("should-not-open-model-while-tools-open"));
    assert!(history_text.contains("final valid answer"));

    let events = history["result"]["events"].as_array().unwrap();
    let call_ev_id = events
        .iter()
        .find(|ev| ev["type"] == "step" && ev["name"] == "tool-call")
        .expect("tool-call event")["id"]
        .as_str()
        .unwrap();
    let completed_events: Vec<&Value> = events
        .iter()
        .filter(|ev| ev["type"] == "step" && ev["name"] == "tool-completed")
        .collect();
    assert_eq!(completed_events.len(), 2);
    for ev in completed_events {
        assert_eq!(ev["data"]["call_event_id"], call_ev_id);
    }
    let result_events: Vec<&Value> = events
        .iter()
        .filter(|ev| ev["type"] == "step" && ev["name"] == "tool-result")
        .collect();
    assert_eq!(result_events.len(), 1);
    assert_eq!(result_events[0]["data"]["call_event_id"], call_ev_id);

    assert!(history_text.contains("queued turn complete"));
    let edit = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": session_id, "parentBranchId": ROOT_BRANCH_ID,
                "at": queued["result"]["event"]["sequence"],
                "submissionId": uuid::Uuid::new_v4().to_string(),
                "text": "changed"
            }),
        )
        .await;
    assert!(
        edit["error"].is_object(),
        "external replacement succeeded: {edit}"
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn security_rejections_for_inactive_turns_forged_facts_unknown_fields_and_bad_drivers() {
    let (_dir, server) = start_server(true).await;
    let mut client = RpcClient::connect_local(&server).await;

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
        MockTurnBehavior::StreamAndCommit {
            resume_token: None,
            oversized_progress: false,
        },
    );
    let _bad_plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mismatched".into(),
        state: mismatched_state,
    });
    let invalid_suffix_state = MockDriverState::new(
        "Invalid_Id",
        MockTurnBehavior::StreamAndCommit {
            resume_token: None,
            oversized_progress: false,
        },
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portable_export_excludes_driver_cursor_and_import_checks_driver_prior_history() {
    let (dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state = MockDriverState::new(
        "mock",
        MockTurnBehavior::RecordChoiceWithTool {
            call_id: "lookup-portable".into(),
            choice: "A".into(),
            tool_output: "portable-tool-output".into(),
            summary_text: "Portable summary A".into(),
            resume_token: Some("tok-portable-source".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;

    let no_history_state = MockDriverState::with_options(
        "no-history",
        "No History Driver",
        false,
        MockTurnBehavior::SimpleText {
            text: "should not run".into(),
            resume_token: None,
        },
    );
    let _no_history_plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@no-history".into(),
        state: no_history_state.clone(),
    });
    wait_for_agent(&mut client, "external:no-history", true).await;

    let source_session =
        create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": source_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "Select Portable Choice A"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": source_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert_eq!(state.tool_executions.load(Ordering::SeqCst), 1);

    let source_turn_session_id = {
        let turns = state.recorded_turns.lock().unwrap();
        assert_eq!(turns.len(), 1);
        turns[0].session_id.clone()
    };

    use dim_agent_runtime::TimelineStore;
    let store = server
        .service::<dim_app_server::storage::SessionStore>()
        .expect("session store");
    let timeline = store.timeline_store();
    let head = timeline
        .head(&dim_agent_runtime::TimelineKey {
            session_id: source_session.clone(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        })
        .await
        .expect("head");
    let stored_reply = timeline
        .query(
            &dim_agent_runtime::TimelineReadScope {
                key: dim_agent_runtime::TimelineKey {
                    session_id: source_session.clone(),
                    branch_id: ROOT_BRANCH_ID.to_owned(),
                },
                through: head,
                segments: vec![dim_agent_runtime::TimelineReadSegment {
                    branch_id: ROOT_BRANCH_ID.to_owned(),
                    from: 1,
                    through: head,
                    stored_through: head,
                    tail: Vec::new(),
                }],
            },
            &dim_agent_runtime::QuerySpec {
                filter: None,
                select: dim_agent_runtime::QuerySelect::Events,
                group_by: Vec::new(),
                pick: None,
                order_by: Vec::new(),
            },
            Some(&dim_agent_runtime::QueryPage {
                limit: std::num::NonZeroU64::new(512).unwrap(),
                after: None,
            }),
        )
        .await
        .expect("query stored timeline");
    let dim_agent_runtime::QueryOutput::Events {
        events: stored_events,
    } = stored_reply.result
    else {
        panic!("expected events");
    };
    assert!(
        stored_events
            .iter()
            .any(|row| row.event.kind.key() == "external_agent/cursor"),
        "source external-driver session should persist external_agent/cursor on its timeline"
    );

    let exported = client
        .rpc("session.export", json!({ "sessionId": source_session }))
        .await;
    assert_ok(&exported);
    let archive = exported["result"]["archive"].clone();
    let exported_events = archive["events"].as_array().unwrap();
    assert!(!exported_events.is_empty());
    assert!(
        exported_events
            .iter()
            .all(|ev| ev["type"] != "external_agent"),
        "portable export must exclude external_agent/cursor recovery state: {exported_events:?}"
    );

    let mut poisoned_archive = archive.clone();
    let next_seq = (exported_events.len() as u64) + 1;
    poisoned_archive["events"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "injected-driver-cursor",
            "sequence": next_seq,
            "create_at": 1_700_000_000_999u64,
            "type": "external_agent",
            "name": "cursor",
            "data": {
                "dimSessionId": source_session,
                "dimBranchId": ROOT_BRANCH_ID,
                "externalSessionId": source_turn_session_id,
                "resumeToken": "tok-portable-source"
            }
        }));
    let rejected_cursor = client
        .rpc(
            "session.import",
            json!({
                "cwd": dir.path().to_string_lossy(),
                "agentId": "external:mock",
                "importKey": "ext-portable-idem",
                "archive": poisoned_archive
            }),
        )
        .await;
    assert_eq!(rejected_cursor["error"]["code"], json!(-32602));

    let rejected_no_history = client
        .rpc(
            "session.import",
            json!({
                "cwd": dir.path().to_string_lossy(),
                "agentId": "external:no-history",
                "importKey": "ext-portable-idem",
                "archive": archive
            }),
        )
        .await;
    assert_eq!(app_error(&rejected_no_history), "unsupported");

    let summaries_before = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries_before);
    assert_eq!(
        summaries_before["result"].as_array().unwrap().len(),
        1,
        "rejected imports must not publish any Session"
    );

    state.set_behavior(MockTurnBehavior::SimpleText {
        text: "Imported follow-up reply".into(),
        resume_token: Some("tok-imported-followup".into()),
    });
    let imported = client
        .rpc(
            "session.import",
            json!({
                "cwd": dir.path().to_string_lossy(),
                "agentId": "external:mock",
                "importKey": "ext-portable-idem",
                "archive": archive
            }),
        )
        .await;
    assert_ok(&imported);
    let imported_session = imported["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(imported_session, source_session);

    assert_ok(
        &client
            .rpc("session.attach", json!({ "sessionId": imported_session }))
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": imported_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    assert_eq!(
        state.recorded_turns.lock().unwrap().len(),
        1,
        "import and attach must not invoke the external driver"
    );
    assert_eq!(
        state.tool_executions.load(Ordering::SeqCst),
        1,
        "import and attach must not replay historical tools"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": imported_session,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "Continue from portable archive"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": imported_session, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    assert_eq!(
        state.tool_executions.load(Ordering::SeqCst),
        1,
        "follow-up turn must not replay historical tools"
    );
    assert_eq!(no_history_state.recorded_turns.lock().unwrap().len(), 0);

    {
        let turns = state.recorded_turns.lock().unwrap();
        assert_eq!(turns.len(), 2);
        let followup = &turns[1];
        assert_ne!(
            followup.session_id, source_turn_session_id,
            "imported session must start a fresh external driver session"
        );
        assert!(
            followup.resume_token.is_none(),
            "imported session must not carry source driver resumeToken"
        );
        assert!(
            followup.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::User
                    && msg.parts.iter().any(|part| {
                        matches!(part, ExternalHistoryPart::Text { text } if text.contains("Select Portable Choice A"))
                    })
            }),
            "first follow-up must receive imported user history: {:?}",
            followup.prior_history
        );
        assert!(
            followup.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::Assistant
                    && msg.parts.iter().any(|part| {
                        matches!(
                            part,
                            ExternalHistoryPart::ToolUse { call_id, name, .. }
                                if call_id == "lookup-portable" && name == "lookup"
                        )
                    })
            }),
            "first follow-up must receive imported tool_use history: {:?}",
            followup.prior_history
        );
        assert!(
            followup.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::ToolResult && msg.parts.iter().any(|part| {
                    matches!(
                        part,
                        ExternalHistoryPart::ToolResult {
                            call_id,
                            content: ToolContent::Text(text),
                            ..
                        } if call_id == "lookup-portable" && text.contains("portable-tool-output")
                    )
                })
            }),
            "first follow-up must receive imported tool_result history: {:?}",
            followup.prior_history
        );
        assert!(
            followup.prior_history.iter().any(|msg| {
                msg.role == ExternalHistoryRole::Assistant
                    && msg.parts.iter().any(|part| {
                        matches!(part, ExternalHistoryPart::Text { text } if text.contains("Portable summary A"))
                    })
            }),
            "first follow-up must receive imported assistant summary: {:?}",
            followup.prior_history
        );
    }

    server.shutdown();
    server.join().await.expect("server shutdown");
}

struct DelayedLoadingExternalAgentPlugin {
    service_name: String,
    state: Arc<MockDriverState>,
    provided: Arc<Notify>,
    release_loading: Arc<Notify>,
}

impl DynPlugin for DelayedLoadingExternalAgentPlugin {
    fn name(&self) -> &str {
        &self.service_name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![host_key(SERVICE_EXTERNAL_TURN_SINK).erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let service_name = self.service_name.clone();
        let state = self.state.clone();
        let provided = self.provided.clone();
        let release_loading = self.release_loading.clone();
        Box::pin(async move {
            let service: Arc<dyn HostDispatch> = Arc::new(MockExternalAgentService {
                ctx: ctx.clone(),
                state,
            });
            ctx.provide_at(host_key(&service_name), service)?;
            provided.notify_waiters();
            release_loading.notified().await;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_loading_driver_registers_when_provider_becomes_active() {
    let (_dir, server) = start_server(false).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state = MockDriverState::new(
        "delayed",
        MockTurnBehavior::SimpleText {
            text: "ok".into(),
            resume_token: None,
        },
    );
    let provided = Arc::new(Notify::new());
    let release_loading = Arc::new(Notify::new());
    let provided_wait = provided.notified();
    tokio::pin!(provided_wait);
    provided_wait.as_mut().enable();

    let plugin = server.root().plugin(DelayedLoadingExternalAgentPlugin {
        service_name: "externalAgent@delayed".into(),
        state: state.clone(),
        provided: provided.clone(),
        release_loading: release_loading.clone(),
    });

    tokio::time::timeout(Duration::from_secs(5), provided_wait)
        .await
        .expect("delayed plugin provided service while loading");
    tokio::time::sleep(Duration::from_millis(50)).await;
    release_loading.notify_waiters();

    let agent = wait_for_agent(&mut client, "external:delayed", true)
        .await
        .expect("delayed driver must register once provider fiber becomes active");
    assert_eq!(agent["driver"]["driverId"], "delayed");

    let probe = client
        .rpc(
            "agent.driver.probe",
            json!({ "agentId": "external:delayed" }),
        )
        .await;
    assert_ok(&probe);
    assert_eq!(probe["result"]["availability"], "ready");

    plugin.dispose().await.expect("dispose delayed plugin");
    wait_for_agent(&mut client, "external:delayed", false).await;

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[derive(Clone)]
struct HookProbe {
    entered: watch::Sender<bool>,
    release: watch::Sender<bool>,
}
impl HookProbe {
    fn new() -> Self {
        Self {
            entered: watch::Sender::new(false),
            release: watch::Sender::new(false),
        }
    }
    async fn holds(&self) {
        let mut entered = self.entered.subscribe();
        let _ = entered.wait_for(|seen| *seen).await;
    }
    fn open(&self) {
        self.release.send_replace(true);
    }
}

struct HookProbePart {
    checks: Key<SubmitChecks>,
    probe: HookProbe,
}
impl DynPlugin for HookProbePart {
    fn name(&self) -> &str {
        "HookProbe"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.checks.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let checks = ctx.require_at(&self.checks)?;
            let probe = self.probe.clone();
            checks.register(ctx, "a_hook_probe".to_owned(), move |request, _| {
                let probe = probe.clone();
                Box::pin(async move {
                    if request.entry == SubmitEntry::Steer {
                        probe.entered.send_replace(true);
                        let mut release = probe.release.subscribe();
                        let _ = release.wait_for(|open| *open).await;
                    }
                    Ok(SubmitCheckReply::Proceed {
                        blocks: Vec::new(),
                        warnings: Vec::new(),
                    })
                })
            })?;
            Ok(Effect::Done)
        })
    }
}

fn enable_project_skill(home: &std::path::Path, name: &str) {
    let root = home.join("work/.agents/skills");
    let root = root.canonicalize().unwrap_or(root);
    let id = format!(
        "workspace:{}:{name}",
        root.to_string_lossy().replace('\\', "/")
    );
    let path = home.join("skills.json");
    let mut document = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .unwrap_or_else(|| json!({"disabledSkillIds": []}));
    let list = document
        .as_object_mut()
        .unwrap()
        .entry("enabledProjectSkillIds")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap();
    if !list.iter().any(|entry| entry.as_str() == Some(&id)) {
        list.push(json!(id));
    }
    std::fs::write(path, serde_json::to_string(&document).unwrap()).unwrap();
}

async fn start_instruction_server(home: &std::path::Path) -> RunningServer {
    start_instruction_server_with(home, None, None).await
}

async fn start_instruction_server_with(
    home: &std::path::Path,
    probe: Option<HookProbe>,
    session_postgres_url_file: Option<std::path::PathBuf>,
) -> RunningServer {
    let native = home.join("native");
    let user = home.join("user");
    let work = home.join("work");
    std::fs::create_dir_all(&native).expect("create native dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o700))
            .expect("set private native permissions");
    }
    std::fs::create_dir_all(&user).expect("create user dir");
    std::fs::create_dir_all(&work).expect("create work dir");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        Default::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    if let Some(probe) = probe {
        builder.require_feature(Feature::new("HookProbe").session(
            "HookProbe",
            move |names: &Names<'_>| {
                Ok(Box::new(HookProbePart {
                    checks: names.key()?,
                    probe: probe.clone(),
                }))
            },
        ));
    }
    let mut config = ServerConfig {
        session_postgres_url_file,
        product_home: Some(home.to_path_buf()),
        platform_home: Some(user),
        target_home: Some(native.clone()),
        file_roots: vec![home.to_path_buf()],
        ..Default::default()
    };
    #[cfg(unix)]
    {
        config.unix_path = Some(native.join("dim.sock"));
    }
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(r"\\.\pipe\dim-ext-instr-{}", uuid::Uuid::new_v4()));
    }
    serve(builder, config).await.expect("server start")
}

fn turn_input_text(turn: &TurnRunRequest) -> String {
    turn.input
        .content
        .iter()
        .filter_map(|block| match block {
            dim_agent_types::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn rule_revoked_in_text(text: &str, source: &str) -> bool {
    text.contains(&format!(
        "<dim-rule source=\"{source}\" scope=\"branch\" op=\"revoke\">"
    ))
}

async fn wait_for_recorded_turns(state: &MockDriverState, count: usize) -> Vec<TurnRunRequest> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let turns = state.recorded_turns.lock().unwrap().clone();
        if turns.len() >= count {
            return turns;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {count} recorded turns; got {}",
            turns.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn submit_and_wait_turn_end(client: &mut RpcClient, session_id: &str, text: &str) {
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
                "text": text,
            }),
        )
        .await;
    assert_ok(&submitted);
    let idle = client
        .rpc(
            "session.idle",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
            }),
        )
        .await;
    assert_ok(&idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_revokes_queued_project_and_user_rules_when_own_session_disables_them() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-rules-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-rules-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    let project_file = work.join("AGENTS.md");
    let user_file = user.join("AGENTS.md");
    std::fs::write(&project_file, "PROJECT_RULE_V1").unwrap();
    std::fs::write(&user_file, "USER_RULE_V1").unwrap();

    let server = start_instruction_server(&root).await;
    let state = MockDriverState::new(
        "rules-own",
        MockTurnBehavior::SimpleText {
            text: "ok".into(),
            resume_token: Some("resume-own".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@rules-own".into(),
        state: state.clone(),
    });

    let mut client = RpcClient::connect_local_with_features(
        &server,
        &[
            "session.host_config.instructions",
            "session.host_config.update.instructions",
        ],
    )
    .await;
    wait_for_agent(&mut client, "external:rules-own", true).await;

    let session_id = create_attached_session(&mut client, &work, Some("external:rules-own")).await;
    submit_and_wait_turn_end(&mut client, &session_id, "task 1").await;

    let turns = wait_for_recorded_turns(&state, 1).await;
    let turn1 = turn_input_text(&turns[0]);
    assert!(turn1.contains("PROJECT_RULE_V1"), "{turn1}");
    assert!(turn1.contains("USER_RULE_V1"), "{turn1}");
    assert!(turn1.contains("task 1"), "{turn1}");

    std::fs::write(&project_file, "PROJECT_RULE_V2").unwrap();
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "adopted");
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);

    let updated = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId": session_id,
                "expectedVersion": 0,
                "projectInstructions": "off",
            }),
        )
        .await;
    assert_ok(&updated);
    let version = updated["result"]["version"].as_u64().expect("version");
    assert!(version > 0);
    assert_eq!(updated["result"]["projectInstructions"], "off");
    assert_eq!(updated["result"]["userInstructions"], "auto");

    submit_and_wait_turn_end(&mut client, &session_id, "task 2").await;
    let turns = wait_for_recorded_turns(&state, 2).await;
    let turn2 = turn_input_text(&turns[1]);
    let project_source = dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS;
    let user_source = dim_agent_capabilities::prompt::sources::USER_INSTRUCTIONS;
    assert!(turn2.contains("task 2"), "{turn2}");
    assert!(rule_revoked_in_text(&turn2, project_source), "{turn2}");
    assert!(
        turn2.rfind("op=\"revoke\"") > turn2.rfind("PROJECT_RULE_V2"),
        "project revocation must follow the queued project rule: {turn2}"
    );
    assert!(!rule_revoked_in_text(&turn2, user_source), "{turn2}");

    submit_and_wait_turn_end(&mut client, &session_id, "task 3").await;
    let turns = wait_for_recorded_turns(&state, 3).await;
    let turn3 = turn_input_text(&turns[2]);
    assert!(turn3.contains("task 3"), "{turn3}");
    assert!(!rule_revoked_in_text(&turn3, project_source), "{turn3}");
    assert!(!rule_revoked_in_text(&turn3, user_source), "{turn3}");

    std::fs::write(&user_file, "USER_RULE_V2").unwrap();
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({ "sessionId": session_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "adopted");
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 3);

    let updated = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId": session_id,
                "expectedVersion": version,
                "userInstructions": "off",
            }),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(updated["result"]["userInstructions"], "off");

    submit_and_wait_turn_end(&mut client, &session_id, "task 4").await;
    let turns = wait_for_recorded_turns(&state, 4).await;
    let turn4 = turn_input_text(&turns[3]);
    assert!(turn4.contains("task 4"), "{turn4}");
    assert!(rule_revoked_in_text(&turn4, user_source), "{turn4}");
    assert!(
        turn4.rfind("op=\"revoke\"") > turn4.rfind("USER_RULE_V2"),
        "user revocation must follow the queued user rule: {turn4}"
    );
    assert!(!rule_revoked_in_text(&turn4, project_source), "{turn4}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_member_revokes_queued_rule_when_parent_session_disables_source() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-member-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-member-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    let project_file = work.join("AGENTS.md");
    let user_file = user.join("AGENTS.md");
    std::fs::write(&project_file, "PROJECT_RULE_V1").unwrap();
    std::fs::write(&user_file, "USER_RULE_V1").unwrap();

    let project_source = dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS;
    let user_source = dim_agent_capabilities::prompt::sources::USER_INSTRUCTIONS;

    let server = start_instruction_server(&root).await;
    let state = MockDriverState::new(
        "rules-member",
        MockTurnBehavior::SimpleText {
            text: "member done".into(),
            resume_token: Some("resume-member-1".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@rules-member".into(),
        state: state.clone(),
    });

    let mut client = RpcClient::connect_local_with_features(
        &server,
        &[
            "session.host_config.instructions",
            "session.host_config.update.instructions",
        ],
    )
    .await;
    wait_for_agent(&mut client, "external:rules-member", true).await;

    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider,
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "http://127.0.0.1:9/v1",
                        "auth": { "type": "anonymous" }
                    },
                    "models": [{
                        "modelId": "alpha",
                        "displayName": "alpha",
                        "status": "active",
                        "capabilities": dim_agent_types::CatalogCapabilities::with_limits(32000, 2048)
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({ "providerId": provider, "modelId": "alpha" }),
            )
            .await,
    );

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": work.to_str().unwrap(),
                "tools": ["agent"],
                "permissionPolicy": { "preset": "read-only", "allowedTools": ["agent"] },
            }),
        )
        .await;
    assert_ok(&created);
    let leader_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({ "sessionId": leader_id }))
            .await,
    );

    let first_req = json!({
        "action": "request",
        "agentId": "external:rules-member",
        "prompt": "delegated task 1",
    });
    submit_and_wait_turn_end(&mut client, &leader_id, &format!("tool:agent {first_req}")).await;
    let turns = wait_for_recorded_turns(&state, 1).await;
    let turn1 = turn_input_text(&turns[0]);
    assert!(turn1.contains("PROJECT_RULE_V1"), "{turn1}");
    assert!(turn1.contains("USER_RULE_V1"), "{turn1}");
    assert!(turn1.contains("delegated task 1"), "{turn1}");

    let leader_session = server
        .agent()
        .unwrap()
        .get_session(&leader_id)
        .expect("leader session loaded");
    let member_id = dim_agent_runtime::testing::chain_events(&leader_session, ROOT_BRANCH_ID, ..)
        .await
        .expect("leader chain events")
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::CollaborationDelivered(
                dim_agent_types::CollaborationDeliveredData {
                    delivery: dim_agent_types::CollaborationDelivery::Ok { session_id, .. },
                    ..
                },
            ) => Some(session_id.clone()),
            _ => None,
        })
        .expect("member session id from collaboration/delivered");
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": member_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    std::fs::write(&project_file, "PROJECT_RULE_V2").unwrap();
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({ "sessionId": member_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "adopted");
    assert_eq!(state.recorded_turns.lock().unwrap().len(), 1);

    let leader_off = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId": leader_id,
                "expectedVersion": 0,
                "projectInstructions": "off",
            }),
        )
        .await;
    assert_ok(&leader_off);
    let leader_version = leader_off["result"]["version"].as_u64().expect("version");

    let member_cfg = client
        .rpc("session.host_config.get", json!({ "sessionId": member_id }))
        .await;
    assert_ok(&member_cfg);
    assert_eq!(member_cfg["result"]["version"], 0);
    assert_eq!(member_cfg["result"]["projectInstructions"], "off");
    assert_eq!(member_cfg["result"]["userInstructions"], "auto");

    let second_req = json!({
        "action": "request",
        "agentId": "external:rules-member",
        "sessionId": member_id,
        "prompt": "delegated task 2",
    });
    submit_and_wait_turn_end(&mut client, &leader_id, &format!("tool:agent {second_req}")).await;
    let turns = wait_for_recorded_turns(&state, 2).await;
    let turn2 = turn_input_text(&turns[1]);
    assert!(turn2.contains("delegated task 2"), "{turn2}");
    assert!(rule_revoked_in_text(&turn2, project_source), "{turn2}");
    assert!(
        turn2.rfind("op=\"revoke\"") > turn2.rfind("PROJECT_RULE_V2"),
        "project revocation must follow the queued project rule: {turn2}"
    );
    assert!(!rule_revoked_in_text(&turn2, user_source), "{turn2}");

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": member_id, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );

    std::fs::write(&user_file, "USER_RULE_V2").unwrap();
    let refreshed = client
        .rpc(
            "session.prompt.refresh",
            json!({ "sessionId": member_id, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&refreshed);
    assert_eq!(refreshed["result"]["outcome"], "adopted");

    let leader_user_off = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId": leader_id,
                "expectedVersion": leader_version,
                "userInstructions": "off",
            }),
        )
        .await;
    assert_ok(&leader_user_off);

    drop(client);
    server.shutdown();
    server.join().await.expect("server shutdown before restart");

    let server = start_instruction_server(&root).await;
    let restarted_state = MockDriverState::new(
        "rules-member",
        MockTurnBehavior::SimpleText {
            text: "member restarted".into(),
            resume_token: Some("resume-member-2".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@rules-member".into(),
        state: restarted_state.clone(),
    });
    let mut client = RpcClient::connect_local_with_features(
        &server,
        &[
            "session.host_config.instructions",
            "session.host_config.update.instructions",
        ],
    )
    .await;
    wait_for_agent(&mut client, "external:rules-member", true).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({ "sessionId": member_id }))
            .await,
    );

    submit_and_wait_turn_end(&mut client, &member_id, "post-restart task 3").await;
    let turns = wait_for_recorded_turns(&restarted_state, 1).await;
    let turn3 = turn_input_text(&turns[0]);
    assert!(turn3.contains("post-restart task 3"), "{turn3}");
    assert!(rule_revoked_in_text(&turn3, user_source), "{turn3}");
    assert!(
        turn3.rfind("op=\"revoke\"") > turn3.rfind("USER_RULE_V2"),
        "user revocation after restart must follow the queued user rule: {turn3}"
    );
    assert!(!rule_revoked_in_text(&turn3, project_source), "{turn3}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_own_session_reopens_project_source_and_delivers_once() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-reopen-own-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-reopen-own-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    let project_file = work.join("AGENTS.md");
    std::fs::write(&project_file, "PROJECT_RULE_V1").unwrap();
    std::fs::write(user.join("AGENTS.md"), "USER_RULE_V1").unwrap();

    let server = start_instruction_server(&root).await;
    let state = MockDriverState::new(
        "reopen-own",
        MockTurnBehavior::SimpleText {
            text: "ok".into(),
            resume_token: Some("resume-reopen-own".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@reopen-own".into(),
        state: state.clone(),
    });
    let mut client = RpcClient::connect_local_with_features(
        &server,
        &[
            "session.host_config.instructions",
            "session.host_config.update.instructions",
        ],
    )
    .await;
    wait_for_agent(&mut client, "external:reopen-own", true).await;
    let session_id = create_attached_session(&mut client, &work, Some("external:reopen-own")).await;
    submit_and_wait_turn_end(&mut client, &session_id, "task 1").await;
    let turns = wait_for_recorded_turns(&state, 1).await;
    assert!(turn_input_text(&turns[0]).contains("PROJECT_RULE_V1"));

    let off = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId": session_id, "expectedVersion": 0, "projectInstructions": "off"}),
        )
        .await;
    assert_ok(&off);
    let version = off["result"]["version"].as_u64().expect("version");
    submit_and_wait_turn_end(&mut client, &session_id, "task 2").await;
    let turns = wait_for_recorded_turns(&state, 2).await;
    assert!(rule_revoked_in_text(
        &turn_input_text(&turns[1]),
        dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS
    ));

    std::fs::write(&project_file, "PROJECT_RULE_V2").unwrap();
    let reopened = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId": session_id, "expectedVersion": version, "projectInstructions": "auto"}),
        )
        .await;
    assert_ok(&reopened);
    assert_eq!(reopened["result"]["projectInstructions"], "auto");

    submit_and_wait_turn_end(&mut client, &session_id, "task 3").await;
    let turns = wait_for_recorded_turns(&state, 3).await;
    let turn3 = turn_input_text(&turns[2]);
    assert!(turn3.contains("PROJECT_RULE_V2"), "{turn3}");
    assert_eq!(turn3.matches("PROJECT_RULE_V2").count(), 1, "{turn3}");
    assert!(
        !rule_revoked_in_text(
            &turn3,
            dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS
        ),
        "{turn3}"
    );

    submit_and_wait_turn_end(&mut client, &session_id, "task 4").await;
    let turns = wait_for_recorded_turns(&state, 4).await;
    let turn4 = turn_input_text(&turns[3]);
    assert!(!turn4.contains("PROJECT_RULE_V2"), "{turn4}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_own_session_adopts_an_updated_skill_selection() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-skills-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-skills-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    for (name, description) in [
        ("docs-style", "Writes product documentation"),
        ("release-ops", "Ships releases"),
    ] {
        let skill = work.join(".agents/skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\nFollow {name}.\n"),
        )
        .unwrap();
        enable_project_skill(&root, name);
    }

    let server = start_instruction_server(&root).await;
    let state = MockDriverState::new(
        "skills-selection",
        MockTurnBehavior::SimpleText {
            text: "ok".into(),
            resume_token: Some("resume-skills-selection".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@skills-selection".into(),
        state: state.clone(),
    });
    let mut client =
        RpcClient::connect_local_with_features(&server, &["session.host_config.update.skills"])
            .await;
    wait_for_agent(&mut client, "external:skills-selection", true).await;
    let session_id =
        create_attached_session(&mut client, &work, Some("external:skills-selection")).await;

    submit_and_wait_turn_end(&mut client, &session_id, "task 1").await;
    let turns = wait_for_recorded_turns(&state, 1).await;
    let first = turn_input_text(&turns[0]);
    assert!(
        first.contains("docs-style") && first.contains("release-ops"),
        "{first}"
    );

    let docs = work.join(".agents/skills/docs-style/SKILL.md");
    std::fs::write(
        &docs,
        "---\nname: docs-style\ndescription: Writes refreshed docs\n---\n\nFollow docs-style.\n",
    )
    .unwrap();
    let mut loading = dim_agent_capabilities::prompt::testing::hold_read_after_check(
        &session_id,
        "load-list:main",
    );
    let mut written = dim_agent_capabilities::prompt::testing::hold_read_after_check(
        &session_id,
        "list-result-consumed:main",
    );
    let cwd = work.to_string_lossy().to_string();
    let mut refreshing =
        RpcClient::connect_local_with_features(&server, &["session.host_config.update.skills"])
            .await;
    let refresh =
        tokio::spawn(async move { refreshing.rpc("skills.refresh", json!({"cwd":cwd})).await });
    tokio::time::timeout(Duration::from_secs(10), loading.arrived())
        .await
        .expect("the refresh loaded the old list before the selection changed");
    let narrowed = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId":session_id,
                "expectedVersion":0,
                "skills":["docs-style"]
            }),
        )
        .await;
    assert_ok(&narrowed);
    assert_eq!(narrowed["result"]["skills"], json!(["docs-style"]));
    let version = narrowed["result"]["version"].clone();
    let mut adopting =
        dim_agent_capabilities::prompt::testing::hold_tool_adopt(&session_id, ROOT_BRANCH_ID);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "task 1b",
                }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(10), adopting.arrived())
        .await
        .expect("the turn selected its inputs before adoption");
    loading.release();
    tokio::time::timeout(Duration::from_secs(10), written.arrived())
        .await
        .expect("the refreshed list was written after selection");
    written.release();
    assert_ok(&refresh.await.expect("the refresh task"));
    adopting.release();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID}),
            )
            .await,
    );
    let turns = wait_for_recorded_turns(&state, 2).await;
    let after_refresh = turn_input_text(&turns[1]);
    let last = &after_refresh[after_refresh
        .rfind("dim/skills/list")
        .unwrap_or_else(|| panic!("no list in turn 1b: {after_refresh}"))..];
    assert!(
        last.contains("Writes refreshed docs")
            && !last.contains("release-ops")
            && after_refresh.matches("dim/skills/list").count() == 1,
        "a turn did not receive the forced pinned list: {after_refresh}"
    );

    submit_and_wait_turn_end(&mut client, &session_id, "task 2").await;
    let turns = wait_for_recorded_turns(&state, 3).await;
    let second = turn_input_text(&turns[2]);
    let last = &second[second
        .rfind("dim/skills/list")
        .unwrap_or_else(|| panic!("no ordinary list in task 2: {second}"))..];
    assert!(
        last.contains("docs-style") && !last.contains("release-ops"),
        "the ordinary copy was not sent after the forced list: {second}"
    );

    let emptied = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":session_id,"expectedVersion":version,"skills":[]}),
        )
        .await;
    assert_ok(&emptied);
    submit_and_wait_turn_end(&mut client, &session_id, "task 3").await;
    let turns = wait_for_recorded_turns(&state, 4).await;
    let third = turn_input_text(&turns[3]);
    assert!(
        !third.contains("docs-style") && !third.contains("release-ops"),
        "{third}"
    );
    assert!(third.contains("cleared=\"true\""), "{third}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

async fn session_skill_names(client: &mut RpcClient, session: &str) -> Vec<String> {
    let listed = client
        .rpc(
            "session.skills",
            json!({"sessionId": session, "branchId": ROOT_BRANCH_ID}),
        )
        .await;
    assert_ok(&listed);
    listed["result"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_owned())
        .collect()
}

async fn wait_session_skill(client: &mut RpcClient, session: &str, name: &str, present: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if session_skill_names(client, session)
            .await
            .iter()
            .any(|offered| offered == name)
            == present
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the Session list never {}\"{name}\"",
            if present { "offered " } else { "dropped " }
        );
        tokio::task::yield_now().await;
    }
}

async fn history_user_text(client: &mut RpcClient, session: &str, input: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let history = client
            .rpc(
                "session.history",
                json!({"sessionId": session, "branchId": ROOT_BRANCH_ID}),
            )
            .await;
        assert_ok(&history);
        if let Some(event) = history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| {
                event["type"] == "input" && event["name"] == "message" && event["id"] == input
            })
        {
            return serde_json::to_string(&event["data"]["user"]).unwrap();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the input \"{input}\" never reached the history"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_first_selection_drops_a_promotion_expansion_after_a_hook() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-skills-first-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-skills-first-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    for (name, description) in [
        ("docs-style", "Writes product documentation"),
        ("release-ops", "Ships releases"),
    ] {
        let skill = work.join(".agents/skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\nFollow {name}.\n"),
        )
        .unwrap();
        enable_project_skill(&root, name);
    }

    let probe = HookProbe::new();
    let server = start_instruction_server_with(&root, Some(probe.clone()), None).await;
    let turn_started = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());
    let state = MockDriverState::new(
        "skills-first-selection",
        MockTurnBehavior::HoldTurnOpen {
            turn_started: turn_started.clone(),
            release_turn: release_turn.clone(),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@skills-first-selection".into(),
        state: state.clone(),
    });
    let mut client =
        RpcClient::connect_local_with_features(&server, &["session.host_config.update.skills"])
            .await;
    wait_for_agent(&mut client, "external:skills-first-selection", true).await;
    let session_id =
        create_attached_session(&mut client, &work, Some("external:skills-first-selection")).await;

    let cwd = work.to_string_lossy().to_string();
    let catalog = client.rpc("skills.catalog", json!({"cwd":cwd})).await;
    assert_ok(&catalog);
    let skill_id = catalog["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "release-ops")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd":cwd,"id":skill_id,"enabled":false}),
            )
            .await,
    );
    wait_session_skill(&mut client, &session_id, "release-ops", false).await;

    let started = turn_started.notified();
    tokio::pin!(started);
    started.as_mut().enable();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID,"text":"turn 1"}),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(10), started)
        .await
        .expect("the first turn opened");

    let queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId":session_id,
                "branchId":ROOT_BRANCH_ID,
                "mode":"queue",
                "text":"$skill: release-ops late-narrowed"
            }),
        )
        .await;
    assert_ok(&queued);
    let queued_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let queued_sequence = queued["result"]["event"]["sequence"].as_u64().unwrap();
    let queued_text = history_user_text(&mut client, &session_id, &queued_id).await;
    assert!(
        !queued_text.contains("Follow release-ops."),
        "the queue expanded a disabled Skill: {queued_text}"
    );

    let mut promoter = RpcClient::connect_local(&server).await;
    let session = session_id.clone();
    let input = queued_id.clone();
    let withdraw = tokio::spawn(async move {
        promoter
            .rpc(
                "session.input.withdraw",
                json!({
                    "sessionId":session,
                    "branchId":ROOT_BRANCH_ID,
                    "inputId":input,
                    "steerSequence":queued_sequence
                }),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), probe.holds())
        .await
        .expect("the promotion reached the hook");

    let narrowed = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":session_id,"expectedVersion":0,"skills":["docs-style"]}),
        )
        .await;
    assert_ok(&narrowed);
    assert_eq!(narrowed["result"]["skills"], json!(["docs-style"]));
    assert_ok(
        &client
            .rpc(
                "skills.set_enabled",
                json!({"cwd":cwd,"id":skill_id,"enabled":true}),
            )
            .await,
    );
    wait_session_skill(&mut client, &session_id, "release-ops", true).await;
    probe.open();
    let promoted = withdraw.await.unwrap();
    assert_ok(&promoted);
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .expect("the promoted steer")
        .to_owned();
    let steer_text = history_user_text(&mut client, &session_id, &steer_id).await;
    assert!(
        !steer_text.contains("Follow release-ops."),
        "the replacement carried a Skill the first selection took away: {steer_text}"
    );

    *state.behavior.lock().unwrap() = MockTurnBehavior::SimpleText {
        text: "ok".into(),
        resume_token: Some("resume-skills-first-selection".into()),
    };
    release_turn.notify_waiters();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID}),
            )
            .await,
    );
    let turns = wait_for_recorded_turns(&state, 2).await;
    let second = turn_input_text(&turns[1]);
    assert!(second.contains("late-narrowed"), "{second}");
    assert!(
        !second.contains("Follow release-ops."),
        "the next driven turn received a Skill the first selection took away: {second}"
    );

    server.shutdown();
    server.join().await.expect("server shutdown");
}

fn report_result_id(data: &dim_agent_types::InputMessageData) -> Option<String> {
    let [dim_agent_types::InputBlock::Raw { text, .. }] = data.blocks.as_slice() else {
        return None;
    };
    text.starts_with("<dim-agent-report ")
        .then(|| text.split_once("resultId \"")?.1.split_once('"'))
        .flatten()
        .map(|(id, _)| id.to_owned())
}

async fn settle_member_result(
    server: &RunningServer,
    client: &mut RpcClient,
    lead: &str,
    member: &str,
    since: u64,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let session = server
            .agent()
            .unwrap()
            .get_session(lead)
            .expect("leader session");
        let events = dim_agent_runtime::testing::chain_events(&session, ROOT_BRANCH_ID, ..)
            .await
            .expect("leader chain events");
        let result = events.iter().find(|event| {
            event.sequence > since
                && matches!(&event.kind, dim_agent_types::EventKind::CollaborationResult(data) if data.session_id == member)
        });
        if let Some(result) = result {
            let reported = events.iter().any(|event| {
                matches!(&event.kind, dim_agent_types::EventKind::InputMessage(data)
                    if report_result_id(data).as_deref() == Some(result.id.as_str()))
            });
            if reported {
                assert_ok(
                    &client
                        .rpc(
                            "session.idle",
                            json!({"sessionId": lead, "branchId": ROOT_BRANCH_ID}),
                        )
                        .await,
                );
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the member result to be taken: {member}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_member_reopens_after_parent_project_reopen() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-reopen-member-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("set private permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-reopen-member-")
        .tempdir()
        .expect("temp dir");
    let root = dir.path().canonicalize().expect("canonical root");
    let work = root.join("work");
    let user = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(work.join("AGENTS.md"), "PROJECT_RULE_V1").unwrap();
    std::fs::write(user.join("AGENTS.md"), "USER_RULE_V1").unwrap();

    let server = start_instruction_server(&root).await;
    let state = MockDriverState::new(
        "reopen-member",
        MockTurnBehavior::SimpleText {
            text: "member done".into(),
            resume_token: Some("resume-reopen-member".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@reopen-member".into(),
        state: state.clone(),
    });
    let mut client = RpcClient::connect_local_with_features(
        &server,
        &[
            "session.host_config.instructions",
            "session.host_config.update.instructions",
        ],
    )
    .await;
    wait_for_agent(&mut client, "external:reopen-member", true).await;

    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider,
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "http://127.0.0.1:9/v1",
                        "auth": { "type": "anonymous" }
                    },
                    "models": [{
                        "modelId": "alpha",
                        "displayName": "alpha",
                        "status": "active",
                        "capabilities": dim_agent_types::CatalogCapabilities::with_limits(32000, 2048)
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId": provider, "modelId": "alpha"}),
            )
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": work.to_str().unwrap(),
                "tools": ["agent"],
                "permissionPolicy": { "preset": "read-only", "allowedTools": ["agent"] },
            }),
        )
        .await;
    assert_ok(&created);
    let leader_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": leader_id}))
            .await,
    );
    let off = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId": leader_id, "expectedVersion": 0, "projectInstructions": "off"}),
        )
        .await;
    assert_ok(&off);
    let version = off["result"]["version"].as_u64().expect("version");
    let leader_session = server
        .agent()
        .unwrap()
        .get_session(&leader_id)
        .expect("leader session loaded");
    let mut since = leader_session.line(ROOT_BRANCH_ID).unwrap().sequence();

    let first_req = json!({
        "action": "request",
        "agentId": "external:reopen-member",
        "prompt": "delegated task 1",
    });
    submit_and_wait_turn_end(&mut client, &leader_id, &format!("tool:agent {first_req}")).await;
    let turns = wait_for_recorded_turns(&state, 1).await;
    let turn1 = turn_input_text(&turns[0]);
    assert!(!turn1.contains("PROJECT_RULE_V1"), "{turn1}");
    assert!(turn1.contains("USER_RULE_V1"), "{turn1}");

    let leader_session = server
        .agent()
        .unwrap()
        .get_session(&leader_id)
        .expect("leader session loaded");
    let member_id = dim_agent_runtime::testing::chain_events(&leader_session, ROOT_BRANCH_ID, ..)
        .await
        .expect("leader chain events")
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::CollaborationDelivered(
                dim_agent_types::CollaborationDeliveredData {
                    delivery: dim_agent_types::CollaborationDelivery::Ok { session_id, .. },
                    ..
                },
            ) => Some(session_id.clone()),
            _ => None,
        })
        .expect("member session id from collaboration/delivered");
    settle_member_result(&server, &mut client, &leader_id, &member_id, since).await;

    let reopened = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId": leader_id, "expectedVersion": version, "projectInstructions": "auto"}),
        )
        .await;
    assert_ok(&reopened);
    assert_eq!(reopened["result"]["projectInstructions"], "auto");

    since = leader_session.line(ROOT_BRANCH_ID).unwrap().sequence();
    let second_req = json!({
        "action": "request",
        "agentId": "external:reopen-member",
        "sessionId": member_id,
        "prompt": "delegated task 2",
    });
    submit_and_wait_turn_end(&mut client, &leader_id, &format!("tool:agent {second_req}")).await;
    let turns = wait_for_recorded_turns(&state, 2).await;
    let turn2 = turn_input_text(&turns[1]);
    assert!(turn2.contains("PROJECT_RULE_V1"), "{turn2}");
    assert_eq!(turn2.matches("PROJECT_RULE_V1").count(), 1, "{turn2}");
    assert!(
        !rule_revoked_in_text(
            &turn2,
            dim_agent_capabilities::prompt::sources::PROJECT_INSTRUCTIONS
        ),
        "{turn2}"
    );
    settle_member_result(&server, &mut client, &leader_id, &member_id, since).await;

    let third_req = json!({
        "action": "request",
        "agentId": "external:reopen-member",
        "sessionId": member_id,
        "prompt": "delegated task 3",
    });
    submit_and_wait_turn_end(&mut client, &leader_id, &format!("tool:agent {third_req}")).await;
    let turns = wait_for_recorded_turns(&state, 3).await;
    let turn3 = turn_input_text(&turns[2]);
    assert!(!turn3.contains("PROJECT_RULE_V1"), "{turn3}");

    server.shutdown();
    server.join().await.expect("server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_question_attention_matches_pre_live_behavior_while_waiting_waits_for_publication()
{
    let (dir, server) = start_server(true).await;
    let mut client = RpcClient::connect_local(&server).await;
    let mut live_observer =
        RpcClient::connect_local_with_features(&server, &[dim_agent_types::TOOL_LIVE_FEATURE])
            .await;
    let state = MockDriverState::new("mock", MockTurnBehavior::RequestQuestion);
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@mock".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:mock", true).await;
    let sid = create_attached_session(&mut client, dir.path(), Some("external:mock")).await;
    assert_ok(
        &live_observer
            .rpc("session.attach", json!({ "sessionId": sid }))
            .await,
    );

    let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
        &sid,
        ROOT_BRANCH_ID,
        "step/tool-call",
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": sid,
                    "branchId": ROOT_BRANCH_ID,
                    "text": "ask me"
                }),
            )
            .await,
    );
    tokio::time::timeout(Duration::from_secs(300), gate.arrived())
        .await
        .unwrap();

    let before = client.rpc("session.attention.list", json!({})).await;
    let pending = client
        .rpc(
            "session.question.pending",
            json!({ "sessionId": sid, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    let live_before = live_observer
        .rpc(
            dim_agent_types::TOOL_LIVE_FEATURE,
            json!({ "sessionId": sid, "branchId": ROOT_BRANCH_ID }),
        )
        .await;
    assert_ok(&before);
    assert_ok(&pending);
    assert_ok(&live_before);
    assert_eq!(
        before["result"]["branches"].as_array().unwrap().len(),
        1,
        "undeclared attention list keeps pre-live count before publication"
    );
    assert_eq!(pending["result"]["batches"].as_array().unwrap().len(), 0);
    let live_before_snap: dim_agent_types::ToolLiveSnapshot =
        serde_json::from_value(live_before["result"].clone()).unwrap();
    assert!(
        live_before_snap.waiting.is_empty(),
        "external question must not enter live waiting before publication"
    );
    assert!(live_before_snap.batch.is_none());

    gate.release();
    let asked = client
        .next_notice(|notice| {
            notice["method"] == "session.event" && notice["params"]["event"]["name"] == "tool-call"
        })
        .await;
    let data = &asked["params"]["event"]["data"];
    let request_id = data["request_id"].as_str().unwrap().to_owned();
    let call_id = data["calls"][0]["id"].as_str().unwrap().to_owned();

    let after = client.rpc("session.attention.list", json!({})).await;
    assert_ok(&after);
    assert_eq!(after["result"]["branches"].as_array().unwrap().len(), 1);

    let live_notice = live_observer
        .next_notice(|notice| {
            notice["method"] == "session.notice"
                && notice["params"]["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
        })
        .await;
    let live_after_snap: dim_agent_types::ToolLiveSnapshot =
        serde_json::from_value(live_notice["params"]["data"].clone()).unwrap();
    assert!(live_after_snap.revision > live_before_snap.revision);
    assert_eq!(
        live_after_snap.waiting,
        vec![dim_agent_types::ToolLiveWaiting {
            request_id: request_id.clone(),
            call_id: call_id.clone(),
        }]
    );

    let reply = client
        .rpc(
            "session.question.respond",
            json!({
                "sessionId": sid,
                "branchId": ROOT_BRANCH_ID,
                "requestId": request_id,
                "callId": call_id,
                "declined": true
            }),
        )
        .await;
    assert_ok(&reply);

    let live_cleared = live_observer
        .next_notice(|notice| {
            notice["method"] == "session.notice"
                && notice["params"]["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
        })
        .await;
    let cleared_snap: dim_agent_types::ToolLiveSnapshot =
        serde_json::from_value(live_cleared["params"]["data"].clone()).unwrap();
    assert!(cleared_snap.revision > live_after_snap.revision);
    assert!(cleared_snap.waiting.is_empty());
    assert!(cleared_snap.batch.is_none());

    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({ "sessionId": sid, "branchId": ROOT_BRANCH_ID }),
            )
            .await,
    );
    server.shutdown();
    server.join().await.expect("server shutdown");
}

fn assert_external_session_preflight_healthy(server: &RunningServer, session_id: &str) {
    let index = server
        .root()
        .get::<dim_app_server::agents::AgentIndex>()
        .expect("agent index");
    let (host, session) = index
        .session(session_id)
        .expect("external session must be loaded");
    assert!(host.is_external(), "expected external AgentHost");
    let session_plugins = session.diagnostics().expect("session diagnostics").plugins;
    let branch_plugins = session
        .line(ROOT_BRANCH_ID)
        .expect("root branch")
        .diagnostics()
        .plugins;
    let scoped: Vec<_> = session_plugins
        .iter()
        .chain(branch_plugins.iter())
        .collect();
    let inactive: Vec<_> = scoped
        .iter()
        .filter(|plugin| plugin.state != rutis::host::FiberState::Active)
        .map(|plugin| {
            let unmet: Vec<_> = plugin
                .injects
                .iter()
                .filter(|dep| dep.status != rutis::host::diagnostics::DependencyStatus::Ready)
                .map(|dep| format!("{} {:?}", dep.key.describe(), dep.status))
                .collect();
            format!("{} ({:?}, unmet={:?})", plugin.name, plugin.state, unmet)
        })
        .collect();
    assert!(
        inactive.is_empty(),
        "external session or root branch has inactive or dangling parts: {inactive:?}"
    );
    let excluded = [
        "Loop",
        "ModelProvider",
        "ToolExecutor",
        "CodeModeBranch",
        "CodeModeSession",
        "ConfiguredModel",
        "PrepareModelHost",
    ];
    for forbidden in excluded {
        assert!(
            !scoped.iter().any(|plugin| plugin.name == forbidden),
            "excluded native part `{forbidden}` was mounted on external session or branch"
        );
    }
    assert!(
        branch_plugins.iter().any(|plugin| {
            plugin.name == "ExternalProxyBranchRunner"
                && plugin.state == rutis::host::FiberState::Active
        }),
        "ExternalProxyBranchRunner must be active"
    );
    assert!(
        branch_plugins.iter().any(|plugin| {
            plugin.name == "ContextUsage" && plugin.state == rutis::host::FiberState::Active
        }),
        "ContextUsage must remain active on external session"
    );
}

async fn start_product_external_server(
    home: &std::path::Path,
    work_dir: &std::path::Path,
    idle_unload_after: Duration,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    dim_agent_capabilities::prompt::sources::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_agent_questions::install(&mut builder);
    let mut config = ServerConfig {
        product_home: Some(home.to_path_buf()),
        target_home: Some(home.join("rust")),
        file_roots: vec![work_dir.to_path_buf()],
        code_mode: Some(dim_codemode::CodeModeConfig::default()),
        idle_unload_after,
        ..Default::default()
    };
    #[cfg(unix)]
    {
        config.unix_path = Some(home.join("dim.sock"));
    }
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(r"\\.\pipe\dim-ext-prod-{}", uuid::Uuid::new_v4()));
    }
    serve(builder, config)
        .await
        .expect("serve product external server")
}

async fn start_configured_model_external_server(
    home: &std::path::Path,
    work_dir: &std::path::Path,
) -> RunningServer {
    use dim_agent_aimux::AimuxModels;
    use dim_agent_aimux::config::{ModelConfigFile, ModelEntry, ProviderConfig};
    use dim_agent_capabilities::history::HistoryRenderer;
    use dim_agent_capabilities::host::{
        CompactionStrategyHost, ContextModelHost, IdentityContext, PrepareContextHost,
    };
    use dim_agent_types::{ModelConfig, ModelId, ModelProtocol};

    let models = Arc::new(
        AimuxModels::from_config(ModelConfigFile {
            default_model: ModelId {
                provider_id: "openai".into(),
                model_id: "gpt-4.1-mini".into(),
            },
            providers: vec![ProviderConfig {
                id: "openai".into(),
                kind: ModelProtocol::OpenaiCompatible,
                api_key_env: None,
                base_url: "http://127.0.0.1:9".into(),
                network: Default::default(),
                headers: Default::default(),
                compatible: None,
                models: vec![ModelEntry {
                    id: "gpt-4.1-mini".into(),
                    context_window: Some(128_000),
                    max_output_tokens: Some(16_384),
                    config: ModelConfig {
                        max_tokens: Some(4_096.0),
                        ..Default::default()
                    },
                }],
            }],
        })
        .expect("configured model catalog"),
    );

    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_with_process_model(&mut builder);
    dim_agent_capabilities::prompt::sources::install(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)));
    dim_agent_aimux::install(&mut builder);

    let mut config = ServerConfig {
        database_path: Some(home.join("dimcode.sqlite")),
        file_roots: vec![work_dir.to_path_buf()],
        model_catalog: Some(models),
        code_mode: Some(dim_codemode::CodeModeConfig::default()),
        ..Default::default()
    };
    #[cfg(unix)]
    {
        config.unix_path = Some(home.join("dim.sock"));
    }
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(r"\\.\pipe\dim-ext-cfg-{}", uuid::Uuid::new_v4()));
    }
    serve(builder, config)
        .await
        .expect("serve configured-model external server")
}

async fn update_idle_branch(
    server: &RunningServer,
    client: &mut RpcClient,
    session_id: &str,
    branch: &str,
) {
    let (_, session) = server
        .service::<dim_app_server::agents::AgentIndex>()
        .unwrap()
        .session(session_id)
        .unwrap();
    assert!(matches!(
        session.line(branch),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    let update = client
        .rpc(
            "session.model.update",
            json!({"sessionId": session_id, "branchId": branch, "modelId": "gemini-neon"}),
        )
        .await;
    assert_ok(&update);
    assert!(session.line(branch).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_product_mode_cold_restore_idle_unload_hot_reload_and_preflight() {
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    use dim_agent_runtime::{BranchOptions, Timeline, TimelineKey};
    use dim_agent_types::{BranchSource, EventKind, InputAppliedData, InputMessageData, InputMode};
    use dim_app_server::storage::SessionStore;

    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-life-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private dir permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-life-")
        .tempdir()
        .expect("temp dir");
    let home = dir.path().join("home");
    let work_dir = dir.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::create_dir_all(&work_dir).unwrap();

    let server = start_product_external_server(&home, &work_dir, Duration::from_millis(150)).await;
    let mut client = RpcClient::connect_local(&server).await;

    let state_gen1 = MockDriverState::new(
        "antigravity",
        MockTurnBehavior::SimpleText {
            text: "gen1-reply".into(),
            resume_token: Some("tok-1".into()),
        },
    );
    let plugin_gen1 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@antigravity".into(),
        state: state_gen1.clone(),
    });
    wait_for_agent(&mut client, "external:antigravity", true).await;

    let preview_new = client
        .rpc(
            "session.model.preview",
            json!({
                "cwd": work_dir,
                "agentId": "external:antigravity",
                "model": { "modelId": "gemini-neon" },
                "modelPreferences": { "reasoningEffort": "high" }
            }),
        )
        .await;
    assert_ok(&preview_new);
    assert_eq!(preview_new["result"]["model"]["providerId"], "antigravity");
    assert_eq!(preview_new["result"]["model"]["modelId"], "gemini-neon");
    assert_eq!(
        preview_new["result"]["modelPreferences"]["reasoningEffort"],
        "high"
    );

    let sid = create_attached_session(&mut client, &work_dir, Some("external:antigravity")).await;
    let preview_existing = client
        .rpc(
            "session.model.preview",
            json!({ "cwd": work_dir, "sessionId": sid }),
        )
        .await;
    assert_ok(&preview_existing);
    assert_eq!(
        preview_existing["result"]["agentId"],
        "external:antigravity"
    );
    assert_eq!(
        preview_existing["result"]["model"]["providerId"],
        "antigravity"
    );

    submit_and_wait_turn_end(&mut client, &sid, "turn 1").await;
    assert_external_session_preflight_healthy(&server, &sid);

    let index = server
        .root()
        .get::<dim_app_server::agents::AgentIndex>()
        .expect("agent index");
    let (_, session) = index.session(&sid).unwrap();
    let create = |prompt: &str| {
        session.branch(
            ROOT_BRANCH_ID.into(),
            0,
            BranchOptions {
                prompt: prompt.into(),
                source: BranchSource::User {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
                title: None,
            },
        )
    };
    let idle = create("idle child").await.unwrap();
    let pending = create("queued child").await.unwrap();
    for child in [&idle, &pending] {
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId": sid, "branchId": child}))
                .await,
        );
    }
    let head = session.line(&idle).unwrap().timeline().committed();
    let update = json!({"sessionId": sid, "branchId": idle, "modelId": "gemini-neon"});
    drop(session);
    drop(client);
    let unload_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while index.session(&sid).is_some() {
        assert!(
            tokio::time::Instant::now() < unload_deadline,
            "idle external session never unloaded"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let saved = Timeline::restore(
        Ctx::root().unwrap(),
        TimelineKey {
            session_id: sid.clone(),
            branch_id: pending.clone(),
        },
        vec![(ROOT_BRANCH_ID.into(), 0)],
        server.service::<SessionStore>().unwrap().timeline_store(),
    )
    .await
    .unwrap();
    let input = saved
        .append(
            EventKind::InputMessage(InputMessageData::text(
                "pending on reload",
                Some(InputMode::Queue),
            ))
            .into(),
        )
        .unwrap();
    saved
        .append(
            EventKind::InputApplied(InputAppliedData {
                input_id: input.id.clone(),
                mode: Some(InputMode::Queue),
            })
            .into(),
        )
        .unwrap();
    dim_agent_runtime::core::close_timeline(&saved)
        .await
        .unwrap();
    drop(saved);
    let mut client = RpcClient::connect_local(&server).await;
    let reattached = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_ok(&reattached);
    let turns = wait_for_recorded_turns(&state_gen1, 4).await;
    assert!(turn_input_text(&turns[3]).contains("pending on reload"));
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": pending}),
            )
            .await,
    );
    update_idle_branch(&server, &mut client, &sid, &idle).await;
    assert_external_session_preflight_healthy(&server, &sid);
    submit_and_wait_turn_end(&mut client, &sid, "turn 2 after idle unload").await;

    plugin_gen1.dispose().await.expect("dispose gen1 driver");
    wait_for_agent(&mut client, "external:antigravity", false).await;

    let offline_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let offline_attach = loop {
        let reply = client
            .rpc("session.attach", json!({ "sessionId": sid }))
            .await;
        if reply["error"]["data"]["appError"] != "service_reloading" {
            break reply;
        }
        assert!(
            tokio::time::Instant::now() < offline_deadline,
            "disposed external driver remained in service_reloading"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        offline_attach["error"]["data"]["appError"], "external_driver_unavailable",
        "offline external attach must report external_driver_unavailable: {offline_attach}"
    );
    assert_eq!(offline_attach["error"]["data"]["driverId"], "antigravity");

    let offline = client.rpc("session.model.update", update.clone()).await;
    assert_eq!(app_error(&offline), "external_driver_unavailable");
    let child_history = client
        .rpc(
            "session.history.static",
            json!({"sessionId": sid, "branchId": idle, "after": 0, "through": head}),
        )
        .await;
    assert_ok(&child_history);
    assert!(
        !child_history["result"]["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(index.session(&sid).is_none());

    let static_history = client
        .rpc(
            "session.history.static",
            json!({ "sessionId": sid, "limit": 50 }),
        )
        .await;
    assert_ok(&static_history);
    assert!(
        !static_history["result"]["events"]
            .as_array()
            .expect("events array")
            .is_empty(),
        "unloaded history read must work while external driver is offline"
    );

    let state_gen2 = MockDriverState::new(
        "antigravity",
        MockTurnBehavior::SimpleText {
            text: "gen2-reply".into(),
            resume_token: Some("tok-2".into()),
        },
    );
    let describe_started = Arc::new(Notify::new());
    let describe_release = Arc::new(Notify::new());
    state_gen2.hold_describe(describe_started.clone(), describe_release.clone());
    let _plugin_gen2 = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@antigravity".into(),
        state: state_gen2.clone(),
    });
    tokio::time::timeout(Duration::from_secs(10), describe_started.notified())
        .await
        .expect("gen2 describe started");

    let starting_attach = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_eq!(
        starting_attach["error"]["data"]["appError"], "service_reloading",
        "starting external driver must report retryable service_reloading: {starting_attach}"
    );

    let starting = client.rpc("session.model.update", update.clone()).await;
    assert_eq!(app_error(&starting), "service_reloading");
    describe_release.notify_waiters();
    wait_for_agent(&mut client, "external:antigravity", true).await;

    let hot_reloaded = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_ok(&hot_reloaded);
    update_idle_branch(&server, &mut client, &sid, &idle).await;
    assert_external_session_preflight_healthy(&server, &sid);
    submit_and_wait_turn_end(&mut client, &sid, "turn 3 after hot reload").await;

    drop(client);
    server.shutdown();
    server.join().await.expect("first product server shutdown");

    let restarted = start_product_external_server(&home, &work_dir, Duration::from_secs(60)).await;
    let mut client = RpcClient::connect_local(&restarted).await;

    let before_driver = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_eq!(
        before_driver["error"]["data"]["appError"], "external_driver_unavailable",
        "restarted daemon before driver registration must report external_driver_unavailable: {before_driver}"
    );
    assert_eq!(before_driver["error"]["data"]["driverId"], "antigravity");

    let offline = client.rpc("session.model.update", update).await;
    assert_eq!(app_error(&offline), "external_driver_unavailable");
    let static_before_driver = client
        .rpc(
            "session.history.static",
            json!({ "sessionId": sid, "limit": 50 }),
        )
        .await;
    assert_ok(&static_before_driver);
    assert!(
        !static_before_driver["result"]["events"]
            .as_array()
            .expect("events array")
            .is_empty(),
        "unloaded history read must work after restart before driver loads"
    );

    let state_restarted = MockDriverState::new(
        "antigravity",
        MockTurnBehavior::SimpleText {
            text: "restarted-reply".into(),
            resume_token: Some("tok-3".into()),
        },
    );
    let _plugin_restarted = restarted.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@antigravity".into(),
        state: state_restarted.clone(),
    });
    wait_for_agent(&mut client, "external:antigravity", true).await;

    let catalog = client.rpc("session.catalog", json!({})).await;
    assert_ok(&catalog);
    assert!(
        catalog["result"]["sessions"]
            .as_array()
            .expect("catalog sessions")
            .iter()
            .any(|entry| entry["sessionId"] == sid),
        "stored external session must appear in session.catalog once driver loads"
    );

    let reopened = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_ok(&reopened);
    update_idle_branch(&restarted, &mut client, &sid, &idle).await;
    assert_external_session_preflight_healthy(&restarted, &sid);
    submit_and_wait_turn_end(&mut client, &sid, "turn 4 after daemon restart").await;

    let turns = wait_for_recorded_turns(&state_restarted, 1).await;
    assert_eq!(turns[0].resume_token.as_deref(), Some("tok-2"));

    restarted.shutdown();
    restarted
        .join()
        .await
        .expect("restarted product server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_agent_configured_model_mode_restores_across_restart_and_preflight() {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("dim-ext-cfg-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("temp dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private dir permissions");
        dir
    };
    #[cfg(not(unix))]
    let dir = tempfile::Builder::new()
        .prefix("dim-ext-cfg-")
        .tempdir()
        .expect("temp dir");
    let home = dir.path().join("home");
    let work_dir = dir.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::create_dir_all(&work_dir).unwrap();

    let server = start_configured_model_external_server(&home, &work_dir).await;
    let mut client = RpcClient::connect_local(&server).await;
    let state = MockDriverState::new(
        "antigravity",
        MockTurnBehavior::SimpleText {
            text: "cfg-turn1".into(),
            resume_token: Some("cfg-tok-1".into()),
        },
    );
    let _plugin = server.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@antigravity".into(),
        state: state.clone(),
    });
    wait_for_agent(&mut client, "external:antigravity", true).await;

    let sid = create_attached_session(&mut client, &work_dir, Some("external:antigravity")).await;
    submit_and_wait_turn_end(&mut client, &sid, "configured mode turn 1").await;
    assert_external_session_preflight_healthy(&server, &sid);

    drop(client);
    server.shutdown();
    server
        .join()
        .await
        .expect("first configured server shutdown");

    let restarted = start_configured_model_external_server(&home, &work_dir).await;
    let mut client = RpcClient::connect_local(&restarted).await;
    let state2 = MockDriverState::new(
        "antigravity",
        MockTurnBehavior::SimpleText {
            text: "cfg-turn2".into(),
            resume_token: Some("cfg-tok-2".into()),
        },
    );
    let _plugin2 = restarted.root().plugin(MockExternalAgentPlugin {
        service_name: "externalAgent@antigravity".into(),
        state: state2.clone(),
    });
    wait_for_agent(&mut client, "external:antigravity", true).await;

    let reopened = client
        .rpc("session.attach", json!({ "sessionId": sid }))
        .await;
    assert_ok(&reopened);
    assert_external_session_preflight_healthy(&restarted, &sid);
    submit_and_wait_turn_end(&mut client, &sid, "configured mode turn 2").await;

    restarted.shutdown();
    restarted
        .join()
        .await
        .expect("restarted configured server shutdown");
}

#[cfg(unix)]
#[path = "transport_flow/acp_v2/external.rs"]
mod acp_v2;
