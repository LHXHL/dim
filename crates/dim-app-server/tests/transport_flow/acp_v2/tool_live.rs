use super::super::deletion::Store;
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
    ModelRequest, TOOL_LIVE_FEATURE, TOOL_LIVE_NOTICE_KIND, TOOL_LIVE_NOTICE_SOURCE, ToolLivePhase,
    ToolLiveSnapshot,
};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(30);

async fn within<T>(what: &str, fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, fut)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what} within {WAIT:?}"))
}

fn question_call(id: &str, text: &str) -> ToolCall {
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

struct TurnBatchesModel {
    turns: Mutex<VecDeque<Vec<ToolCall>>>,
}

impl TurnBatchesModel {
    fn new(turns: Vec<Vec<ToolCall>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
        }
    }
}

impl ModelDriver for TurnBatchesModel {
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
                message_id: "batch-model".into(),
            })];
            if calls.is_empty() {
                chunks.push(Ok(ModelChunk::Text("done".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id: "batch-model".into(),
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
                message_id: "batch-model".into(),
                reason: ModelStopReason::ToolUse,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct ControlledTools {
    read_entered: Notify,
    read_release: Notify,
    fail_entered: Notify,
    fail_release: Notify,
}

impl ControlledTools {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            read_entered: Notify::new(),
            read_release: Notify::new(),
            fail_entered: Notify::new(),
            fail_release: Notify::new(),
        })
    }
}

impl ToolDriver for ControlledTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut slow_read = dim_agent_capabilities::tool_registry::definition(
            "slow_read",
            "Blocking concurrent read",
            json!({"type": "object"}),
        );
        slow_read.risk = Some("read".into());
        let mut fail_read = dim_agent_capabilities::tool_registry::definition(
            "fail_read",
            "Blocking concurrent failing read",
            json!({"type": "object"}),
        );
        fail_read.risk = Some("read".into());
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
        vec![slow_read, fail_read, write_a, write_b]
    }

    fn concurrency(&self, call: &ToolCall) -> ToolConcurrency {
        match call.name.as_str() {
            "slow_read" | "fail_read" => ToolConcurrency::Concurrent,
            _ => ToolConcurrency::Exclusive,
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
                "slow_read" => {
                    self.read_entered.notify_one();
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                        _ = self.read_release.notified() => Ok(ToolResult::text("read output")),
                    }
                }
                "fail_read" => {
                    self.fail_entered.notify_one();
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(ToolResult::error("cancelled")),
                        _ = self.fail_release.notified() => Ok(ToolResult::error("read failed")),
                    }
                }
                _ => Ok(ToolResult::text("written")),
            }
        })
    }
}

struct LivePeer {
    peer: Peer,
    requests: Vec<Value>,
    cancels: Vec<Value>,
}

impl LivePeer {
    async fn connect(server: &RunningServer) -> Self {
        Self::from_peer(Peer::connect(server).await).await
    }

    async fn v1(peer: Peer) -> Self {
        let mut live = LivePeer {
            peer,
            requests: Vec::new(),
            cancels: Vec::new(),
        };
        let init = live
            .ok(
                "initialize",
                json!({"protocolVersion":1,
            "clientCapabilities":{"elicitation":{"form":{}}}}),
            )
            .await;
        assert_eq!(init["protocolVersion"], 1);
        live
    }

    async fn from_peer(mut peer: Peer) -> Self {
        let init = peer
            .ok(
                "initialize",
                json!({
                    "protocolVersion": 2,
                    "info": {"name": "live-test", "version": "1"},
                    "capabilities": {"elicitation": {"form": {}}}
                }),
            )
            .await;
        assert_eq!(init["protocolVersion"], 2, "{init}");
        Self {
            peer,
            requests: Vec::new(),
            cancels: Vec::new(),
        }
    }

    async fn read_frame(&mut self) -> Value {
        let mut line = String::new();
        let count = within("ACP frame", self.peer.stream.read_line(&mut line))
            .await
            .unwrap();
        assert_ne!(count, 0, "unexpected ACP EOF");
        serde_json::from_str(&line).unwrap()
    }

    fn record(&mut self, frame: Value) {
        match frame["method"].as_str() {
            Some("session/update") => self.peer.updates.push(frame["params"]["update"].clone()),
            Some("$/cancel_request") => self.cancels.push(frame),
            Some(_) => self.requests.push(frame),
            None => panic!("unexpected response frame: {frame}"),
        }
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let id = self.peer.send(method, params).await;
        loop {
            let frame = self.read_frame().await;
            if frame["id"] == id && frame.get("method").is_none() {
                assert!(frame["result"].is_object(), "{method}: {frame}");
                return frame["result"].clone();
            }
            self.record(frame);
        }
    }

    async fn respond(&mut self, request: &Value, result: Value) {
        let frame = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
        self.peer
            .stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn barrier(&mut self) {
        self.ok("session/list", json!({})).await;
    }

    async fn wait_state(&mut self, expected: &str) -> Value {
        let mut index = 0;
        loop {
            while index < self.peer.updates.len() {
                let u = &self.peer.updates[index];
                index += 1;
                if u["sessionUpdate"] == "state_update" && u["state"] == expected {
                    return u.clone();
                }
            }
            let frame = self.read_frame().await;
            self.record(frame);
        }
    }

    async fn wait_request(&mut self, method: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        loop {
            if let Some(pos) = self
                .requests
                .iter()
                .position(|r| r["method"] == method && predicate(r))
            {
                return self.requests.remove(pos);
            }
            let frame = self.read_frame().await;
            self.record(frame);
        }
    }

    async fn wait_cancel(&mut self, request_id: &Value) {
        loop {
            if let Some(pos) = self
                .cancels
                .iter()
                .position(|c| &c["params"]["requestId"] == request_id)
            {
                self.cancels.remove(pos);
                return;
            }
            let frame = self.read_frame().await;
            self.record(frame);
        }
    }

    fn states(&self) -> Vec<&str> {
        self.peer
            .updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "state_update")
            .filter_map(|u| u["state"].as_str())
            .collect()
    }

    async fn finish(self) {
        self.peer.finish().await;
    }
}

async fn create_live_session(
    native: &mut Client,
    cwd: &std::path::Path,
    tools: Value,
    allowed: Value,
) -> String {
    let created = native
        .rpc(
            "session.create",
            json!({
                "cwd": cwd,
                "interactive": true,
                "tools": tools,
                "permissionPolicy": {"preset": "read-only", "allowedTools": allowed}
            }),
        )
        .await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

async fn read_live_snapshot(client: &mut Client, sid: &str, branch: &str) -> ToolLiveSnapshot {
    let reply = client
        .rpc(
            TOOL_LIVE_FEATURE,
            json!({"sessionId": sid, "branchId": branch}),
        )
        .await;
    assert_ok(&reply);
    serde_json::from_value(reply["result"].clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_and_question_batch_reports_requires_action_before_batch_result() {
    let store = Store::new();
    let tools = ControlledTools::new();
    let model = Arc::new(TurnBatchesModel::new(vec![vec![
        ToolCall {
            id: "read-1".into(),
            name: "slow_read".into(),
            input: Default::default(),
        },
        question_call("q-1", "Proceed?"),
    ]]));
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut native = Client::new_version(&server, false, 3).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["slow_read", "ask_user"]),
        json!(["slow_read", "ask_user"]),
    )
    .await;
    let mut peer = LivePeer::connect(&server).await;
    peer.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    peer.peer.updates.clear();

    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "go"}]}),
    )
    .await;
    within("slow_read entered", tools.read_entered.notified()).await;
    let form = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-1\""))
        })
        .await;
    peer.barrier().await;
    assert_eq!(peer.states(), ["running"], "{:?}", peer.peer.updates);
    assert!(
        peer.peer
            .updates
            .iter()
            .filter(|u| {
                u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"]
                        .as_str()
                        .is_some_and(|id| id.contains("\"read-1\""))
            })
            .all(|u| u.get("status").is_none_or(|s| s == "pending")),
        "active live phase must not promote tool card to in_progress: {:?}",
        peer.peer.updates
    );

    tools.read_release.notify_one();
    peer.wait_state("requires_action").await;
    assert!(
        peer.peer
            .updates
            .iter()
            .filter(|u| {
                u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"]
                        .as_str()
                        .is_some_and(|id| id.contains("\"read-1\""))
            })
            .all(|u| u.get("status").is_none_or(|s| s == "pending")),
        "ended live phase must not settle tool card before batch result: {:?}",
        peer.peer.updates
    );

    peer.peer.updates.clear();
    peer.respond(&form, json!({"action": "accept", "content": {"q0": "Yes"}}))
        .await;
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    assert_eq!(
        peer.states(),
        ["running", "idle"],
        "{:?}",
        peer.peer.updates
    );
    assert!(
        peer.peer.updates.iter().any(|u| {
            u["sessionUpdate"] == "tool_call_update"
                && u["toolCallId"]
                    .as_str()
                    .is_some_and(|id| id.contains("\"read-1\""))
                && u["status"] == "completed"
        }),
        "batch result settles tool card: {:?}",
        peer.peer.updates
    );

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_reload_reopens_a_rejected_question_on_the_same_connection() {
    let store = Store::new();
    let tool = Arc::new(super::super::reload::HoldTool::default());
    let model = Arc::new(TurnBatchesModel::new(vec![
        vec![ToolCall {
            id: "hold-1".into(),
            name: "hold".into(),
            input: Default::default(),
        }],
        vec![question_call("q-1", "Proceed?")],
    ]));
    let server = launch_inner_with_model(
        tool.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();
    let mut other = Client::new_version(&server, false, 3).await;
    let held = create_live_session(&mut other, &store.0, json!(["hold"]), json!(["hold"])).await;
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":held,"branchId":"main","text":"hold","mode":"queue"}),
            )
            .await,
    );
    within("the blocking tool", tool.started.notified()).await;

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["ask_user"]),
        json!(["ask_user"]),
    )
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let mut peer = LivePeer::connect(&server).await;
    peer.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "ask"}]}),
    )
    .await;
    let form = peer.wait_request("elicitation/create", |_| true).await;
    peer.wait_state("requires_action").await;
    peer.peer.updates.clear();
    let before = read_live_snapshot(&mut native, &sid, "main").await;
    assert_eq!(before.waiting.len(), 1);

    let stop = other
        .send("session.stop", json!({"sessionId":held,"branchId":"main"}))
        .await;
    assert_ok(&other.rpc("daemon.ping", json!({})).await);
    let mut restart = Box::pin(server.restart("Rpc"));
    within("RPC dispatch to pause", async {
        loop {
            tokio::select! {
                biased;
                result = &mut restart => panic!("reload ended early: {result:?}"),
                ping = native.rpc("daemon.ping", json!({})) => {
                    if ping["error"]["data"]["appError"] == "service_reloading" {
                        break;
                    }
                    assert_ok(&ping);
                }
            }
        }
    })
    .await;
    peer.respond(&form, json!({"action":"accept","content":{"q0":"Yes"}}))
        .await;
    let retry = peer.wait_request("elicitation/create", |_| true).await;
    assert_ne!(retry["id"], form["id"]);
    assert_eq!(retry["params"], form["params"]);
    tool.release.notify_one();
    within("RPC reload", restart).await.unwrap();
    assert_ok(&other.response(stop).await);
    peer.barrier().await;
    let after = read_live_snapshot(&mut native, &sid, "main").await;
    assert_eq!(after.waiting, before.waiting);
    peer.respond(&retry, json!({"action":"accept","content":{"q0":"No"}}))
        .await;
    assert_eq!(peer.wait_state("idle").await["stopReason"], "end_turn");
    peer.barrier().await;
    assert!(peer.requests.is_empty(), "{:?}", peer.requests);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_questions_two_clients_withdraws_only_answered_without_flashing() {
    let store = Store::new();
    let model = Arc::new(TurnBatchesModel::new(vec![vec![
        question_call("q-1", "First?"),
        question_call("q-2", "Second?"),
    ]]));
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["ask_user"]),
        json!(["ask_user"]),
    )
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let mut peer = LivePeer::connect(&server).await;
    peer.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    peer.peer.updates.clear();

    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "ask two"}]}),
    )
    .await;
    let form_1 = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-1\""))
        })
        .await;
    let form_2 = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-2\""))
        })
        .await;
    peer.wait_state("requires_action").await;
    peer.peer.updates.clear();

    let live = read_live_snapshot(&mut native, &sid, "main").await;
    let request_id = live.waiting[0].request_id.clone();
    assert_ok(
        &native
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "q-1",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );

    peer.wait_cancel(&form_1["id"]).await;
    peer.barrier().await;
    assert!(
        peer.cancels.is_empty(),
        "second question must stay open: {:?}",
        peer.cancels
    );
    assert!(
        peer.states().is_empty(),
        "answering one of two questions must not flash state: {:?}",
        peer.peer.updates
    );

    peer.respond(
        &form_1,
        json!({"action": "accept", "content": {"q0": "No"}}),
    )
    .await;
    peer.barrier().await;
    assert!(peer.states().is_empty());

    peer.respond(
        &form_2,
        json!({"action": "accept", "content": {"q0": "Yes"}}),
    )
    .await;
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    assert_eq!(
        peer.states(),
        ["running", "idle"],
        "{:?}",
        peer.peer.updates
    );

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_batch_attach_fast_resume_and_reconnect_show_only_open_questions() {
    let store = Store::new();
    let tools = ControlledTools::new();
    let model = Arc::new(TurnBatchesModel::new(vec![vec![
        ToolCall {
            id: "read-1".into(),
            name: "slow_read".into(),
            input: Default::default(),
        },
        question_call("q-1", "Already answered?"),
        question_call("q-2", "Still open?"),
    ]]));
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["slow_read", "ask_user"]),
        json!(["slow_read", "ask_user"]),
    )
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );
    within("slow_read entered", tools.read_entered.notified()).await;

    let mut snap = read_live_snapshot(&mut native, &sid, "main").await;
    while snap.waiting.len() < 2 {
        let notice = within("waiting notice", native.notice("session.notice")).await;
        if notice["params"]["source"] == TOOL_LIVE_NOTICE_SOURCE
            && notice["params"]["kind"] == TOOL_LIVE_NOTICE_KIND
        {
            snap = serde_json::from_value(notice["params"]["data"].clone()).unwrap();
        }
    }
    let request_id = snap.waiting[0].request_id.clone();
    assert_ok(
        &native
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "q-1",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );
    tools.read_release.notify_one();
    loop {
        let current = read_live_snapshot(&mut native, &sid, "main").await;
        let read_ended = current.batch.as_ref().is_some_and(|b| {
            b.calls
                .iter()
                .any(|c| c.call_id == "read-1" && c.phase == ToolLivePhase::Ended)
        });
        if read_ended && current.waiting.len() == 1 && current.waiting[0].call_id == "q-2" {
            break;
        }
        let _ = within("read ended notice", native.notice("session.notice")).await;
    }

    let (peer, _) = mount_gateway(server.unix_path.as_ref().unwrap(), false).await;
    let mut v1 = LivePeer::v1(peer).await;
    let load = json!({"sessionId":sid,"cwd":store.0,"mcpServers":[]});
    v1.ok("session/load", load.clone()).await;
    let open = v1.wait_request("elicitation/create", |_| true).await;
    assert_eq!(
        open["params"]["toolCallId"],
        json!(["main", request_id, "q-2"]).to_string()
    );
    v1.ok("session/load", load).await;
    v1.barrier().await;
    assert!(v1.requests.is_empty(), "{:?}", v1.requests);
    assert!(v1.cancels.is_empty());
    v1.finish().await;

    let mut mid = LivePeer::connect(&server).await;
    mid.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    assert_eq!(mid.states(), ["requires_action"], "{:?}", mid.peer.updates);
    let q2_mid = mid
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-2\""))
        })
        .await;
    mid.barrier().await;
    assert!(
        mid.requests.is_empty(),
        "answered q-1 must never open on mid-batch attach: {:?}",
        mid.requests
    );

    mid.peer.updates.clear();
    mid.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    assert_eq!(mid.states(), ["requires_action"], "{:?}", mid.peer.updates);
    mid.barrier().await;
    assert!(
        mid.requests.is_empty(),
        "fast resume must not open answered q-1 or duplicate q-2: {:?}",
        mid.requests
    );
    let _ = q2_mid;
    mid.finish().await;

    let mut replay = LivePeer::connect(&server).await;
    replay
        .ok(
            "session/resume",
            json!({"sessionId": sid, "cwd": store.0, "replayFrom": {"type": "start"}}),
        )
        .await;
    assert_eq!(
        replay.states(),
        ["requires_action"],
        "{:?}",
        replay.peer.updates
    );
    let _ = replay
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-2\""))
        })
        .await;
    replay.barrier().await;
    assert!(replay.requests.is_empty(), "{:?}", replay.requests);
    replay.finish().await;

    let proxy_dir = temp_dir("acp-v2-live-proxy-");
    let proxy_path = proxy_dir.path().join("proxy.sock");
    let proxy_listener = tokio::net::UnixListener::bind(&proxy_path).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(
        &proxy_path,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let real_path = server.unix_path.clone().unwrap();
    let cut = Arc::new(Notify::new());
    let cut_trigger = cut.clone();
    let reconnected = Arc::new(Notify::new());
    let reconnected_signal = reconnected.clone();
    let proxy = tokio::spawn(async move {
        for attempt in 0..2 {
            let Ok((downstream, _)) = proxy_listener.accept().await else {
                break;
            };
            if attempt == 1 {
                reconnected_signal.notify_one();
            }
            let upstream = UnixStream::connect(&real_path).await.unwrap();
            let (mut d_read, mut d_write) = downstream.into_split();
            let (mut u_read, mut u_write) = upstream.into_split();
            let copy = async {
                let a = tokio::io::copy(&mut d_read, &mut u_write);
                let b = tokio::io::copy(&mut u_read, &mut d_write);
                let _ = tokio::join!(a, b);
            };
            if attempt == 0 {
                tokio::select! {
                    _ = cut_trigger.notified() => {}
                    _ = copy => {}
                }
            } else {
                copy.await;
            }
        }
    });

    let mut proxy_peer = LivePeer::from_peer(Peer::connect_to(proxy_path, None).await).await;
    proxy_peer
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    assert_eq!(proxy_peer.states(), ["requires_action"]);
    let first_q2 = proxy_peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-2\""))
        })
        .await;
    proxy_peer.peer.updates.clear();

    cut.notify_one();
    proxy_peer.wait_cancel(&first_q2["id"]).await;
    within("proxy reconnect", reconnected.notified()).await;
    let reissued_q2 = proxy_peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-2\""))
        })
        .await;
    assert_ne!(reissued_q2["id"], first_q2["id"]);
    proxy_peer.barrier().await;
    assert!(
        proxy_peer.requests.is_empty(),
        "reconnect must not open answered q-1: {:?}",
        proxy_peer.requests
    );
    assert!(
        !proxy_peer.states().contains(&"running"),
        "reconnect must not flash running: {:?}",
        proxy_peer.peer.updates
    );

    proxy_peer.peer.updates.clear();
    proxy_peer
        .respond(
            &reissued_q2,
            json!({"action": "accept", "content": {"q0": "Yes"}}),
        )
        .await;
    let idle = proxy_peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    assert_eq!(proxy_peer.states(), ["running", "idle"]);

    proxy_peer.finish().await;
    proxy.abort();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_segment_approval_keeps_requires_action_and_deny_cancel_error_settle_cleanly() {
    let store = Store::new();
    let workspace = temp_dir("acp-v2-live-ws-");
    let outside = temp_dir("acp-v2-live-outside-");
    let outside_a = outside.path().join("a.txt").to_string_lossy().into_owned();
    let outside_b = outside.path().join("b.txt").to_string_lossy().into_owned();
    let tools = ControlledTools::new();
    let model = Arc::new(TurnBatchesModel::new(vec![
        vec![
            ToolCall {
                id: "seg-1".into(),
                name: "write_a".into(),
                input: serde_json::from_value(json!({"path": outside_a})).unwrap(),
            },
            ToolCall {
                id: "seg-2".into(),
                name: "write_b".into(),
                input: serde_json::from_value(json!({"path": outside_b})).unwrap(),
            },
        ],
        vec![
            ToolCall {
                id: "seg-3".into(),
                name: "write_a".into(),
                input: serde_json::from_value(json!({"path": outside_a})).unwrap(),
            },
            ToolCall {
                id: "seg-4".into(),
                name: "write_b".into(),
                input: serde_json::from_value(json!({"path": outside_b})).unwrap(),
            },
        ],
        vec![
            ToolCall {
                id: "fail-1".into(),
                name: "fail_read".into(),
                input: Default::default(),
            },
            question_call("q-err", "Continue after error?"),
        ],
    ]));
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut native = Client::new_version(&server, false, 3).await;
    let created = native
        .rpc(
            "session.create",
            json!({
                "cwd": workspace.path(),
                "interactive": true,
                "tools": ["write_a", "write_b", "fail_read", "ask_user"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["fail_read", "ask_user"]
                }
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut peer = LivePeer::connect(&server).await;
    peer.ok(
        "session/resume",
        json!({"sessionId": sid, "cwd": workspace.path()}),
    )
    .await;
    peer.peer.updates.clear();

    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "turn 1"}]}),
    )
    .await;
    let perm_1 = peer
        .wait_request("session/request_permission", |r| {
            r["params"]["subject"]["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"seg-1\""))
        })
        .await;
    let perm_2 = peer
        .wait_request("session/request_permission", |r| {
            r["params"]["subject"]["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"seg-2\""))
        })
        .await;
    peer.wait_state("requires_action").await;
    peer.peer.updates.clear();

    peer.respond(
        &perm_2,
        json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}),
    )
    .await;
    peer.barrier().await;
    assert!(
        peer.states().is_empty(),
        "approving later segment while earlier waits must not flash running: {:?}",
        peer.peer.updates
    );

    peer.respond(
        &perm_1,
        json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}}),
    )
    .await;
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    assert_eq!(
        peer.states(),
        ["running", "idle"],
        "{:?}",
        peer.peer.updates
    );

    peer.peer.updates.clear();
    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "turn 2"}]}),
    )
    .await;
    let perm_3 = peer
        .wait_request("session/request_permission", |r| {
            r["params"]["subject"]["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"seg-3\""))
        })
        .await;
    let perm_4 = peer
        .wait_request("session/request_permission", |r| {
            r["params"]["subject"]["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"seg-4\""))
        })
        .await;
    peer.wait_state("requires_action").await;
    peer.peer.updates.clear();

    peer.respond(
        &perm_4,
        json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}),
    )
    .await;
    peer.barrier().await;
    assert!(peer.states().is_empty(), "{:?}", peer.peer.updates);

    peer.peer
        .notify("session/cancel", json!({"sessionId": sid}))
        .await;
    peer.wait_cancel(&perm_3["id"]).await;
    let cancelled = peer.wait_state("idle").await;
    assert_eq!(cancelled["stopReason"], "cancelled");
    assert_eq!(
        peer.states(),
        ["idle"],
        "cancel from requires_action must not flash running: {:?}",
        peer.peer.updates
    );

    peer.peer.updates.clear();
    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "turn 3"}]}),
    )
    .await;
    within("fail_read entered", tools.fail_entered.notified()).await;
    let err_form = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-err\""))
        })
        .await;
    peer.barrier().await;
    assert_eq!(peer.states(), ["running"], "{:?}", peer.peer.updates);

    tools.fail_release.notify_one();
    peer.wait_state("requires_action").await;
    peer.peer.updates.clear();

    peer.respond(
        &err_form,
        json!({"action": "accept", "content": {"q0": "Yes"}}),
    )
    .await;
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    assert_eq!(
        peer.states(),
        ["running", "idle"],
        "{:?}",
        peer.peer.updates
    );
    assert!(
        peer.peer.updates.iter().any(|u| {
            u["sessionUpdate"] == "tool_call_update"
                && u["toolCallId"]
                    .as_str()
                    .is_some_and(|id| id.contains("\"fail-1\""))
                && u["status"] == "failed"
        }),
        "failing tool settles as failed on batch result: {:?}",
        peer.peer.updates
    );

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

pub(super) async fn mount_gateway(endpoint: &std::path::Path, dual: bool) -> (Peer, Vec<String>) {
    let protocols = if dual {
        dim_acp::Protocols::Auto
    } else {
        dim_acp::Protocols::default()
    };
    let native = dim_client::Client::connect_with_features(
        &dim_client::ConnectionConfig {
            endpoint: endpoint.to_owned(),
            server: dim_client::Server {
                program: "unused".into(),
                embedded: false,
            },
            profile: None,
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
        dim_acp::NATIVE_FEATURES,
    )
    .await
    .unwrap();
    let negotiated = native.features().to_vec();
    let (peer, gateway) = tokio::io::duplex(65536);
    let (reader, writer) = tokio::io::split(gateway);
    let (gateway, finished) = AcpGateway::new(
        native,
        Io {
            reader: Box::new(reader),
            writer: Box::new(writer),
        },
        None,
        env!("CARGO_PKG_VERSION").into(),
    );
    let gateway = gateway.protocols(protocols);
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let peer = Peer {
        stream: BufReader::new(peer),
        root,
        mounted,
        finished,
        updates: Vec::new(),
        next_id: 0,
    };
    (peer, negotiated)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_reconnect_keeps_the_next_turns_question() {
    reconnect_across_turns(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_reconnect_keeps_the_next_turns_question() {
    reconnect_across_turns(true).await;
}

async fn reconnect_across_turns(v2: bool) {
    use futures_util::FutureExt;

    async fn completed(native: &mut Client) {
        loop {
            let notice = native.notice("session.event").await;
            let event = &notice["params"]["event"];
            if event["type"] == "turn" && event["name"] == "end" {
                assert_eq!(event["data"]["status"], "completed", "{event}");
                return;
            }
        }
    }

    let store = Store::new();
    let model = Arc::new(TurnBatchesModel::new(vec![
        vec![],
        vec![question_call("q-2", "Proceed?")],
    ]));
    let server = launch_inner_with_model(
        ControlledTools::new(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();
    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["ask_user"]),
        json!(["ask_user"]),
    )
    .await;
    assert_ok(&native.rpc("session.attach", json!({"sessionId":sid})).await);

    let dir = private_temp_dir("acp-reconnect");
    let path = dir.path().join("proxy.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let connect = || async {
        let (downstream, _) = listener.accept().await.unwrap();
        let upstream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        (downstream, upstream)
    };
    let forward = || {
        connect().map(|(mut downstream, mut upstream)| {
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
            })
        })
    };
    let ((peer, _), relay) = within("gateway connection", async {
        tokio::join!(mount_gateway(&path, v2), forward())
    })
    .await;
    let mut peer = if v2 {
        let mut live = LivePeer::from_peer(peer).await;
        live.ok("session/resume", json!({"sessionId":sid,"cwd":store.0}))
            .await;
        live
    } else {
        let mut live = LivePeer::v1(peer).await;
        live.ok(
            "session/load",
            json!({"sessionId":sid,"cwd":store.0,"mcpServers":[]}),
        )
        .await;
        live
    };
    relay.abort();
    assert!(relay.await.unwrap_err().is_cancelled());
    let submit = |text: &str| json!({"sessionId":sid,"branchId":"main","text":text});
    assert_ok(&native.rpc("session.submit", submit("first")).await);
    within("first turn end", completed(&mut native)).await;
    assert_ok(&native.rpc("session.submit", submit("second")).await);
    within("second turn question", async {
        loop {
            let notice = native.notice("session.notice").await;
            if notice["params"]["source"] == TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["data"]["waiting"][0]["callId"] == "q-2"
            {
                break;
            }
        }
    })
    .await;
    let relay = within("gateway reconnection", forward()).await;
    let form = peer.wait_request("elicitation/create", |_| true).await;
    peer.peer.updates.clear();
    peer.respond(&form, json!({"action":"accept","content":{"q0":"No"}}))
        .await;
    within("second turn end", completed(&mut native)).await;
    if v2 {
        assert_eq!(peer.wait_state("idle").await["stopReason"], "end_turn");
    }
    peer.barrier().await;
    assert!(peer.requests.is_empty(), "{:?}", peer.requests);
    peer.finish().await;
    within("gateway disconnect", relay).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_real_server_behavior_and_frames_stay_unchanged() {
    let store = Store::new();
    let tools = ControlledTools::new();
    let model = Arc::new(TurnBatchesModel::new(vec![vec![
        ToolCall {
            id: "read-1".into(),
            name: "slow_read".into(),
            input: Default::default(),
        },
        question_call("q-1", "Continue?"),
    ]]));
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["slow_read", "ask_user"]),
        json!(["slow_read", "ask_user"]),
    )
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let endpoint = server.unix_path.as_ref().unwrap();
    let (mut v1_only, only_features) = mount_gateway(endpoint, false).await;
    let (mut v1_dual, dual_features) = mount_gateway(endpoint, true).await;
    assert!(
        only_features.iter().any(|f| f == TOOL_LIVE_FEATURE),
        "v1-only must negotiate session.tool.live: {only_features:?}"
    );
    assert!(
        dual_features.iter().any(|f| f == TOOL_LIVE_FEATURE),
        "dual v2-capable connection negotiates session.tool.live: {dual_features:?}"
    );

    let init_params = json!({
        "protocolVersion": 1,
        "clientCapabilities": {"elicitation": {"form": {}}}
    });
    let init_only = v1_only.ok("initialize", init_params.clone()).await;
    let init_dual = v1_dual.ok("initialize", init_params).await;
    assert_eq!(init_only, init_dual);
    assert_eq!(init_only["protocolVersion"], 1);

    let load_params = json!({"sessionId": sid, "cwd": store.0, "mcpServers": []});
    let load_only = v1_only.ok("session/load", load_params.clone()).await;
    let load_dual = v1_dual.ok("session/load", load_params).await;
    assert_eq!(load_only, load_dual);

    let mut only_frames = Vec::new();
    let mut dual_frames = Vec::new();

    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );
    within("slow_read entered", tools.read_entered.notified()).await;

    async fn read_until_elicitation(peer: &mut Peer, out: &mut Vec<Value>) -> Value {
        loop {
            let mut line = String::new();
            let n = within("v1 frame", peer.stream.read_line(&mut line))
                .await
                .unwrap();
            assert_ne!(n, 0);
            let frame: Value = serde_json::from_str(&line).unwrap();
            let method = frame["method"].as_str().unwrap().to_owned();
            out.push(frame.clone());
            if method == "elicitation/create" {
                return frame;
            }
        }
    }
    let (only_form, dual_form) = tokio::join!(
        read_until_elicitation(&mut v1_only, &mut only_frames),
        read_until_elicitation(&mut v1_dual, &mut dual_frames),
    );
    assert_eq!(only_form["params"], dual_form["params"]);

    tools.read_release.notify_one();
    loop {
        let current = read_live_snapshot(&mut native, &sid, "main").await;
        if current.batch.as_ref().is_some_and(|b| {
            b.calls
                .iter()
                .any(|c| c.call_id == "read-1" && c.phase == ToolLivePhase::Ended)
        }) {
            break;
        }
        let _ = within("live notice", native.notice("session.notice")).await;
    }

    let request_id = read_live_snapshot(&mut native, &sid, "main").await.waiting[0]
        .request_id
        .clone();
    assert_ok(
        &native
            .rpc(
                "session.question.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "callId": "q-1",
                    "answers": [{"questionId": "1", "selected": ["Yes"]}]
                }),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    async fn drain_to_list(peer: &mut Peer, out: &mut Vec<Value>) {
        let id = peer.send("session/list", json!({})).await;
        loop {
            let mut line = String::new();
            let n = within("v1 frame", peer.stream.read_line(&mut line))
                .await
                .unwrap();
            assert_ne!(n, 0);
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["id"] == id && frame.get("method").is_none() {
                break;
            }
            out.push(frame);
        }
    }
    tokio::join!(
        drain_to_list(&mut v1_only, &mut only_frames),
        drain_to_list(&mut v1_dual, &mut dual_frames),
    );

    let normalize = |frames: &[Value]| -> Vec<Value> {
        frames
            .iter()
            .map(|f| {
                let mut f = f.clone();
                if f.get("method").is_some() && f.get("id").is_some() {
                    f["id"] = json!("req");
                }
                if f["method"] == "$/cancel_request" {
                    f["params"]["requestId"] = json!("req");
                }
                f
            })
            .collect()
    };
    assert_eq!(normalize(&only_frames), normalize(&dual_frames));
    assert!(
        only_frames
            .iter()
            .all(|f| f["params"]["update"]["sessionUpdate"] != "state_update"),
        "{only_frames:?}"
    );

    v1_only.finish().await;
    v1_dual.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_session_surfaces_question_published_before_attach() {
    question_before_attach(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_surfaces_question_published_before_attach_once() {
    question_before_attach(true).await;
}

async fn question_before_attach(fork: bool) {
    let store = Store::new();
    let mut cfg = store.config();
    cfg.session_defaults.tools = Some(vec!["ask_user".into()]);
    cfg.session_defaults.permission_policy.allowed_tools = vec!["ask_user".into()];
    let mut batches = vec![vec![question_call("q-1", "Start?")]];
    if fork {
        batches.insert(0, vec![]);
    }
    let model = Arc::new(TurnBatchesModel::new(batches));
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(model),
        cfg,
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();
    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let mut peer = LivePeer::connect(&server).await;

    let source = if fork {
        let id = create_live_session(
            &mut native,
            &store.0,
            json!(["ask_user"]),
            json!(["ask_user"]),
        )
        .await;
        assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":"initial"}),
                )
                .await,
        );
        assert_ok(
            &native
                .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
                .await,
        );
        Some(id)
    } else {
        None
    };
    let hold = server.hold_next_attach_registration().unwrap();
    let req = match &source {
        Some(id) => {
            peer.peer
                .send("session/fork", json!({"sessionId":id,"cwd":store.0}))
                .await
        }
        None => peer.peer.send("session/new", json!({"cwd": store.0})).await,
    };
    within(
        "gateway before listener registration",
        hold.entered.notified(),
    )
    .await;

    let listed = native.rpc("session.summaries", json!({})).await;
    assert_ok(&listed);
    let sid = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"].as_str() != source.as_deref())
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "go"}),
            )
            .await,
    );
    within("published question", async {
        loop {
            let notice = native.notice("session.notice").await;
            if notice["params"]["source"] == TOOL_LIVE_NOTICE_SOURCE
                && notice["params"]["kind"] == TOOL_LIVE_NOTICE_KIND
                && notice["params"]["data"]["waiting"][0]["callId"] == "q-1"
            {
                break;
            }
        }
    })
    .await;

    let before = read_live_snapshot(&mut native, &sid, "main").await;
    assert_eq!(before.waiting.len(), 1);
    hold.release.notify_one();

    loop {
        let frame = peer.read_frame().await;
        if frame["id"] == req && frame.get("method").is_none() {
            assert_eq!(frame["result"]["sessionId"], sid, "{frame}");
            break;
        }
        peer.record(frame);
    }

    let form = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("q-1"))
        })
        .await;
    peer.wait_state("requires_action").await;
    if fork {
        peer.ok("session/resume", json!({"sessionId":sid,"cwd":store.0}))
            .await;
        peer.barrier().await;
        assert!(peer.states().contains(&"running"));
        assert_eq!(peer.states().last(), Some(&"requires_action"));
        assert!(
            !peer
                .requests
                .iter()
                .any(|r| r["method"] == "elicitation/create")
        );
        peer.peer.updates.clear();
    } else {
        assert_eq!(peer.states(), ["requires_action"]);
    }

    peer.respond(&form, json!({"action": "accept", "content": {"q0": "Yes"}}))
        .await;
    peer.wait_state("idle").await;

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Default)]
struct GatedHookSources {
    callbacks: Mutex<Vec<HookCallbackRegistration>>,
}

impl ReadHookSources for GatedHookSources {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gated_admission_never_flashes_denied_and_delivers_side_branch_form_once() {
    let store = Store::new();
    let hook_home = temp_dir("acp-v2-gated-question-home-");
    let platform = HostPlatform::from_facts(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "test",
            reason: "test".into(),
        })
        .unwrap()
        .with_home(hook_home.path()),
    )
    .unwrap();
    let hook_sources = Arc::new(GatedHookSources::default());
    let deny_next = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate_entered = Arc::new(Notify::new());
    let gate_release = Arc::new(Notify::new());
    {
        let deny_next = deny_next.clone();
        let gate_entered = gate_entered.clone();
        let gate_release = gate_release.clone();
        hook_sources
            .callbacks
            .lock()
            .unwrap()
            .push(HookCallbackRegistration {
                id: 1,
                plugin: "test-question-gate".into(),
                event: CallbackHookEvent::PreToolUse,
                matcher: Some("ask_user".into()),
                timeout_ms: Some(10_000),
                on_failure: OnFailure::Block,
                lifetime: CancellationToken::new(),
                callback: Arc::new(move |_event, _cancelled| {
                    let deny_next = deny_next.clone();
                    let gate_entered = gate_entered.clone();
                    let gate_release = gate_release.clone();
                    Box::pin(async move {
                        gate_entered.notify_one();
                        gate_release.notified().await;
                        if deny_next.load(std::sync::atomic::Ordering::SeqCst) {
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
    let model = Arc::new(TurnBatchesModel::new(vec![
        vec![question_call("q-denied-main", "Should never flash?")],
        vec![],
        vec![question_call("q-side-admit", "From side branch?")],
        vec![question_call("q-side-deny", "Side branch denied?")],
    ]));
    let sources_for_builder = hook_sources.clone();
    let server = launch_inner_with_model(
        Arc::new(MockTools),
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

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["ask_user", "branch"]),
        json!(["ask_user", "branch"]),
    )
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let mut main_peer = LivePeer::connect(&server).await;
    main_peer
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    main_peer.peer.updates.clear();

    main_peer
        .ok(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "denied turn"}]}),
        )
        .await;
    within("PreToolUse gate entered on main", gate_entered.notified()).await;
    main_peer.barrier().await;
    assert!(
        main_peer.requests.is_empty(),
        "gated ask_user must not emit form before admission: {:?}",
        main_peer.requests
    );
    assert!(
        !main_peer.states().contains(&"requires_action"),
        "gated ask_user must not flash requires_action: {:?}",
        main_peer.peer.updates
    );

    gate_release.notify_one();
    let idle = main_peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    main_peer.barrier().await;
    assert!(
        main_peer.requests.is_empty(),
        "denied ask_user must never flash a form: {:?}",
        main_peer.requests
    );
    assert!(
        !main_peer.states().contains(&"requires_action"),
        "denied ask_user must never flash requires_action: {:?}",
        main_peer.peer.updates
    );
    main_peer.finish().await;

    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let created = native
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid,
                "parentBranchId": "main",
                "prompt": "seed side branch",
                "at": session.line("main").unwrap().timeline().sequence()
            }),
        )
        .await;
    assert_ok(&created);
    let side = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &native
            .rpc("session.idle", json!({"sessionId": sid, "branchId": side}))
            .await,
    );

    deny_next.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": side, "text": "ask on side"}),
            )
            .await,
    );
    within("PreToolUse gate entered on side", gate_entered.notified()).await;
    within("side tool-call published", async {
        loop {
            let pending = native
                .rpc(
                    "session.question.pending",
                    json!({"sessionId": sid, "branchId": side}),
                )
                .await;
            if pending["result"]["batches"]
                .as_array()
                .is_some_and(|batches| !batches.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        read_live_snapshot(&mut native, &sid, &side)
            .await
            .waiting
            .is_empty()
    );

    let mut side_attach = LivePeer::connect(&server).await;
    side_attach
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    side_attach.barrier().await;
    assert!(
        side_attach.requests.is_empty(),
        "attaching on main during gated side-branch admission must not emit form before admission: {:?}",
        side_attach.requests
    );

    gate_release.notify_one();
    let form = side_attach
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-side-admit\""))
        })
        .await;
    side_attach.barrier().await;
    assert!(
        side_attach.requests.is_empty(),
        "admitted side-branch question must emit exactly one form: {:?}",
        side_attach.requests
    );

    side_attach
        .respond(&form, json!({"action": "accept", "content": {"q0": "Yes"}}))
        .await;
    assert_ok(
        &native
            .rpc("session.idle", json!({"sessionId": sid, "branchId": side}))
            .await,
    );
    let side_events = dim_agent_runtime::testing::branch_events(&session, &side, ..)
        .await
        .unwrap();
    let answered = side_events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::ToolResult(data) => data
                .results
                .iter()
                .find(|result| result.call_id == "q-side-admit")
                .map(|result| result.result.clone()),
            _ => None,
        })
        .expect("side branch question settled");
    assert_eq!(answered.is_error, None);
    assert_eq!(
        answered.content,
        dim_agent_types::ToolContent::Text(
            "User answered:\n1. From side branch?\n   -> Yes".into()
        )
    );
    side_attach.finish().await;

    deny_next.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": side, "text": "deny on side"}),
            )
            .await,
    );
    within(
        "PreToolUse gate entered on side deny",
        gate_entered.notified(),
    )
    .await;
    within("side denied tool-call published", async {
        loop {
            let pending = native
                .rpc(
                    "session.question.pending",
                    json!({"sessionId": sid, "branchId": side}),
                )
                .await;
            if pending["result"]["batches"]
                .as_array()
                .is_some_and(|batches| !batches.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    let mut side_deny_attach = LivePeer::connect(&server).await;
    side_deny_attach
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    side_deny_attach.barrier().await;
    assert!(side_deny_attach.requests.is_empty());

    gate_release.notify_one();
    assert_ok(
        &native
            .rpc("session.idle", json!({"sessionId": sid, "branchId": side}))
            .await,
    );
    side_deny_attach.barrier().await;
    assert!(
        side_deny_attach.requests.is_empty(),
        "denied side-branch question must never flash on attaching client: {:?}",
        side_deny_attach.requests
    );
    side_deny_attach.finish().await;

    server.shutdown();
    server.join().await.unwrap();
}

struct GatedExclusiveTools {
    entered: Notify,
    release: Notify,
}

impl ToolDriver for GatedExclusiveTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut def = dim_agent_capabilities::tool_registry::definition(
            "slow_exclusive",
            "Gated exclusive tool",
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
                _ = self.release.notified() => Ok(ToolResult::text("exclusive done")),
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exclusive_tool_gates_following_question_across_acp_v2_reconnect() {
    let store = Store::new();
    let hook_home = temp_dir("acp-v2-exclusive-question-home-");
    let platform = HostPlatform::from_facts(
        HostFacts::from_process(ShellStatus::Unavailable {
            code: "test",
            reason: "test".into(),
        })
        .unwrap()
        .with_home(hook_home.path()),
    )
    .unwrap();
    let hook_sources = Arc::new(GatedHookSources::default());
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
                plugin: "test-acp-exclusive-question-guard".into(),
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
    let tools = Arc::new(GatedExclusiveTools {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let model = Arc::new(TurnBatchesModel::new(vec![
        vec![
            ToolCall {
                id: "ex-1".into(),
                name: "slow_exclusive".into(),
                input: Default::default(),
            },
            question_call("q-eligible", "Proceed after exclusive?"),
        ],
        vec![
            ToolCall {
                id: "ex-2".into(),
                name: "slow_exclusive".into(),
                input: Default::default(),
            },
            question_call("q-denied", "Never open after exclusive?"),
        ],
    ]));
    let sources_for_builder = hook_sources.clone();
    let server = launch_inner_with_model(
        tools.clone(),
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

    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let sid = create_live_session(
        &mut native,
        &store.0,
        json!(["slow_exclusive", "ask_user"]),
        json!(["slow_exclusive", "ask_user"]),
    )
    .await;

    let mut peer = LivePeer::connect(&server).await;
    peer.ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    peer.peer.updates.clear();

    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "turn 1"}]}),
    )
    .await;
    within("slow_exclusive entered turn 1", tools.entered.notified()).await;
    within("turn 1 pending body published", async {
        loop {
            let pending = native
                .rpc(
                    "session.question.pending",
                    json!({"sessionId": sid, "branchId": "main"}),
                )
                .await;
            if pending["result"]["batches"]
                .as_array()
                .is_some_and(|batches| !batches.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    peer.barrier().await;
    assert_eq!(peer.states(), ["running"], "{:?}", peer.peer.updates);
    assert!(
        peer.requests.is_empty(),
        "question behind gated exclusive tool must not open before eligible: {:?}",
        peer.requests
    );

    let mut reconnected_while_gated = LivePeer::connect(&server).await;
    reconnected_while_gated
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    assert_eq!(
        reconnected_while_gated.states(),
        ["running"],
        "{:?}",
        reconnected_while_gated.peer.updates
    );
    reconnected_while_gated.barrier().await;
    assert!(
        reconnected_while_gated.requests.is_empty(),
        "reconnecting while exclusive tool runs must not open queued question: {:?}",
        reconnected_while_gated.requests
    );
    reconnected_while_gated.finish().await;

    tools.release.notify_one();
    let form = peer
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-eligible\""))
        })
        .await;
    peer.wait_state("requires_action").await;

    let mut reconnected_when_eligible = LivePeer::connect(&server).await;
    reconnected_when_eligible
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    assert_eq!(
        reconnected_when_eligible.states(),
        ["requires_action"],
        "{:?}",
        reconnected_when_eligible.peer.updates
    );
    let reconnected_form = reconnected_when_eligible
        .wait_request("elicitation/create", |r| {
            r["params"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("\"q-eligible\""))
        })
        .await;
    reconnected_when_eligible.barrier().await;
    assert!(
        reconnected_when_eligible.requests.is_empty(),
        "reconnecting once eligible must emit exactly one form: {:?}",
        reconnected_when_eligible.requests
    );

    reconnected_when_eligible
        .respond(
            &reconnected_form,
            json!({"action": "accept", "content": {"q0": "Yes"}}),
        )
        .await;
    peer.wait_cancel(&form["id"]).await;
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    reconnected_when_eligible.wait_state("idle").await;
    reconnected_when_eligible.finish().await;

    gate_deny.store(true, std::sync::atomic::Ordering::SeqCst);
    peer.peer.updates.clear();
    peer.ok(
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "turn 2"}]}),
    )
    .await;
    within("slow_exclusive entered turn 2", tools.entered.notified()).await;
    within("PreToolUse entered turn 2", hook_entered.notified()).await;
    peer.barrier().await;
    assert_eq!(peer.states(), ["running"], "{:?}", peer.peer.updates);
    assert!(peer.requests.is_empty());

    tools.release.notify_one();
    within("ex-2 ended while q-denied still gated", async {
        loop {
            let live = read_live_snapshot(&mut native, &sid, "main").await;
            let ex2_ended = live.batch.as_ref().is_some_and(|batch| {
                batch
                    .calls
                    .iter()
                    .any(|call| call.call_id == "ex-2" && call.phase == ToolLivePhase::Ended)
            });
            if ex2_ended {
                assert!(live.waiting.is_empty());
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    let mut reconnected_while_denied_gated = LivePeer::connect(&server).await;
    reconnected_while_denied_gated
        .ok("session/resume", json!({"sessionId": sid, "cwd": store.0}))
        .await;
    reconnected_while_denied_gated.barrier().await;
    assert!(
        reconnected_while_denied_gated.requests.is_empty(),
        "reconnecting while denied question is gated must not emit form: {:?}",
        reconnected_while_denied_gated.requests
    );
    assert!(
        !reconnected_while_denied_gated
            .states()
            .contains(&"requires_action"),
        "{:?}",
        reconnected_while_denied_gated.peer.updates
    );

    hook_release.notify_one();
    let idle = peer.wait_state("idle").await;
    assert_eq!(idle["stopReason"], "end_turn");
    peer.barrier().await;
    assert!(
        peer.requests.is_empty(),
        "denied question after exclusive tool must never flash a form: {:?}",
        peer.requests
    );
    assert!(
        !peer.states().contains(&"requires_action"),
        "denied question after exclusive tool must never flash requires_action: {:?}",
        peer.peer.updates
    );
    reconnected_while_denied_gated.wait_state("idle").await;
    reconnected_while_denied_gated.barrier().await;
    assert!(reconnected_while_denied_gated.requests.is_empty());
    assert!(
        !reconnected_while_denied_gated
            .states()
            .contains(&"requires_action")
    );
    reconnected_while_denied_gated.finish().await;

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_question_waits_for_exclusive_tool() {
    v1_question_after_admission(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_question_waits_for_approval() {
    v1_question_after_admission(true).await;
}

async fn v1_question_after_admission(approval: bool) {
    let store = Store::new();
    let outside = temp_dir("acp-v1-outside-");
    let exclusive = Arc::new(GatedExclusiveTools {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let (tools, first, allowed): (Arc<dyn ToolDriver>, _, _) = if approval {
        (ControlledTools::new(), "write_a", json!(["ask_user"]))
    } else {
        (
            exclusive.clone(),
            "slow_exclusive",
            json!(["slow_exclusive", "ask_user"]),
        )
    };
    let model = Arc::new(TurnBatchesModel::new(vec![vec![
        ToolCall {
            id: "first".into(),
            name: first.into(),
            input: if approval {
                serde_json::from_value(json!({"path":outside.path().join("a.txt")})).unwrap()
            } else {
                Default::default()
            },
        },
        question_call("q", "Proceed?"),
    ]]));
    let server = launch_inner_with_model(
        tools,
        Some(model),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_questions::install,
    )
    .await
    .unwrap();
    let mut native = Client::new_version_offering(&server, false, 3, &[TOOL_LIVE_FEATURE]).await;
    let created = native
        .rpc(
            "session.create",
            json!({
                "cwd":store.0,"interactive":true,"tools":[first,"ask_user"],
                "permissionPolicy":{"preset":"workspace-write","allowedTools":allowed}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&native.rpc("session.attach", json!({"sessionId":sid})).await);
    let (peer, _) = mount_gateway(server.unix_path.as_ref().unwrap(), false).await;
    let mut peer = LivePeer::v1(peer).await;
    peer.ok(
        "session/load",
        json!({"sessionId":sid,"cwd":store.0,"mcpServers":[]}),
    )
    .await;
    let prompt = peer
        .peer
        .send(
            "session/prompt",
            json!({
                "sessionId":sid,"prompt":[{"type":"text","text":"go"}]
            }),
        )
        .await;
    let permission = if approval {
        Some(
            peer.wait_request("session/request_permission", |_| true)
                .await,
        )
    } else {
        within("exclusive entered", exclusive.entered.notified()).await;
        None
    };
    let before = read_live_snapshot(&mut native, sid, "main").await;
    assert!(before.waiting.is_empty());
    let request = before.batch.unwrap().request_id;
    let tool_id = json!(["main", request, "q"]).to_string();
    while !peer.peer.updates.iter().any(|u| u["toolCallId"] == tool_id) {
        let frame = peer.read_frame().await;
        peer.record(frame);
    }
    peer.barrier().await;
    assert!(
        peer.requests.is_empty(),
        "premature form: {:?}",
        peer.requests
    );
    if let Some(permission) = permission {
        peer.respond(
            &permission,
            json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
        )
        .await;
    } else {
        exclusive.release.notify_one();
    }
    let form = peer.wait_request("elicitation/create", |_| true).await;
    assert_eq!(form["params"]["toolCallId"], tool_id);
    let live = read_live_snapshot(&mut native, sid, "main").await;
    assert_eq!(live.waiting.len(), 1);
    assert_eq!(live.waiting[0].request_id, request);
    assert_eq!(live.waiting[0].call_id, "q");
    peer.respond(&form, json!({"action":"accept","content":{"q0":"Yes"}}))
        .await;
    let reply = within("prompt reply", peer.peer.reply(prompt)).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn");
    within("accepted answer", async {
        loop {
            let n = native.notice("session.event").await;
            let event = &n["params"]["event"];
            if event["name"] == "tool-result" {
                let result = &event["data"]["results"][1];
                assert_eq!(result["call_id"], "q");
                assert_eq!(
                    result["result"]["structuredContent"]["answers"][0]["selected"][0],
                    "Yes"
                );
                break;
            }
        }
    })
    .await;
    peer.barrier().await;
    assert!(peer.requests.is_empty());
    assert!(peer.states().is_empty());
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}
