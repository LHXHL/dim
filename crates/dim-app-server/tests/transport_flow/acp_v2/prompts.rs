use super::*;
use dim_agent_capabilities::host::{HostError, ModelConnection, ModelStream};
use dim_agent_runtime::{Session, testing::branch_events};
use dim_agent_types::ModelRequest;
use tokio::sync::mpsc;

type Reply = oneshot::Sender<Result<(), HostError>>;
struct Model(mpsc::UnboundedSender<Reply>, AtomicBool);

impl ModelDriver for Model {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if self.1.load(Ordering::SeqCst) {
                let (tx, rx) = oneshot::channel();
                self.0.send(tx).unwrap();
                tokio::select! {
                    _=cancel.cancelled()=>return Err(HostError::Cancelled("stopped".into())),
                    result=rx=>result.unwrap()?,
                }
            }
            defaults::adapters::EchoModel
                .invoke(request, connection, cancel)
                .await
        })
    }
}

struct Fixture {
    store: super::super::deletion::Store,
    model: Arc<Model>,
    calls: mpsc::UnboundedReceiver<Reply>,
    server: Option<RunningServer>,
    peer: Peer,
    id: String,
}

fn prompt(id: &str, key: &str) -> Value {
    json!({"sessionId":id,"idempotencyKey":key,"prompt":[{"type":"text","text":key}]})
}

impl Peer {
    async fn notify(&mut self, method: &str, params: Value) {
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn ended(&mut self, count: usize) {
        while self
            .updates
            .iter()
            .filter(|u| u.get("stopReason").is_some())
            .count()
            < count
        {
            let frame = self.read().await;
            self.update(frame);
        }
    }
    async fn accepted(&mut self, request: u64) -> String {
        let frame = self.reply(request).await;
        frame["result"]["messageId"]
            .as_str()
            .unwrap_or_else(|| panic!("{frame}"))
            .to_owned()
    }
}

impl Fixture {
    async fn start() -> Self {
        let store = super::super::deletion::Store::new();
        let (tx, calls) = mpsc::unbounded_channel();
        let model = Arc::new(Model(tx, AtomicBool::new(true)));
        let (server, _) =
            launch_with_model(Arc::new(MockTools), model.clone(), store.config()).await;
        let mut peer = Peer::connect(&server).await;
        peer.initialize().await;
        let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
        let id = opened["sessionId"].as_str().unwrap().to_owned();
        Self {
            store,
            model,
            calls,
            server: Some(server),
            peer,
            id,
        }
    }
    fn server(&self) -> &RunningServer {
        self.server.as_ref().unwrap()
    }
    fn session(&self) -> Session {
        self.server()
            .agent()
            .unwrap()
            .get_session(&self.id)
            .unwrap()
    }
    async fn restart(&mut self) {
        let server = self.server.take().unwrap();
        server.shutdown();
        server.join().await.unwrap();
        let (server, _) =
            launch_with_model(Arc::new(MockTools), self.model.clone(), self.store.config()).await;
        self.server = Some(server);
        self.reconnect().await;
    }
    async fn reconnect(&mut self) {
        let mut peer = Peer::connect(self.server()).await;
        peer.initialize().await;
        std::mem::swap(&mut self.peer, &mut peer);
        peer.finish().await;
        self.attach().await;
    }
    async fn cold_restart(mut self) -> Self {
        self.peer.finish().await;
        let server = self.server.as_ref().unwrap();
        let agent = server.agent().unwrap();
        settled("idle session unloaded", async {
            while agent.get_session(&self.id).is_some() || server.has_session_slot(&self.id) {
                server.unload_idle_sessions().await;
                tokio::task::yield_now().await;
            }
        })
        .await;
        self.peer = Peer::connect(server).await;
        self.peer.initialize().await;
        self.attach().await;
        self
    }
    async fn attach(&mut self) {
        self.peer
            .ok(
                "_test/attach",
                json!({"sessionId":self.id,"cwd":self.store.0}),
            )
            .await;
    }
    async fn send(&mut self, key: &str) -> u64 {
        self.peer
            .send("session/prompt", prompt(&self.id, key))
            .await
    }
    async fn call(&mut self) -> Reply {
        settled("model call", self.calls.recv()).await.unwrap()
    }
    async fn hold(&mut self) -> Reply {
        let first = self.send("first").await;
        self.peer.accepted(first).await;
        self.call().await
    }
    async fn cancel_idle(&mut self) {
        let session = self.session();
        let mut dispatched = session.dispatch_watch("main").unwrap();
        let before = session.sequence("main").unwrap();
        self.peer
            .notify("session/cancel", json!({"sessionId":self.id}))
            .await;
        settled("idle stop recorded", async {
            loop {
                if branch_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .any(|event| {
                        event.sequence > before && matches!(event.kind, EventKind::StopInterrupt(_))
                    })
                {
                    return;
                }
                dispatched.changed().await.unwrap();
            }
        })
        .await;
    }
    async fn inputs(&self, branch: &str, count: usize) -> Vec<String> {
        let session = self.session();
        let mut dispatched = session.dispatch_watch(branch).unwrap();
        settled("queued inputs", async {
            loop {
                let ids: Vec<_> = branch_events(&session, branch, ..)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter_map(|e| match &e.kind {
                        EventKind::InputMessage(d)
                            if d.user.is_some() && d.submission_id.is_some() =>
                        {
                            Some(e.id.clone())
                        }
                        _ => None,
                    })
                    .collect();
                if ids.len() >= count {
                    return ids;
                }
                dispatched.changed().await.unwrap();
            }
        })
        .await
    }
    async fn finish(self) {
        self.peer.finish().await;
        let server = self.server.unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_prompts_acknowledge_each_release_in_order() {
    let mut f = Fixture::start().await;
    for key in ["".to_owned(), "x".repeat(256)] {
        f.peer
            .error("session/prompt", prompt(&f.id, &key), -32602)
            .await;
    }
    let first = f.hold().await;
    let second = f.send("second").await;
    let duplicate = f.send("second").await;
    let third = f.send("third").await;
    let ids = f.inputs("main", 3).await;
    assert_eq!(ids.len(), 3);
    f.peer.ok("session/list", json!({})).await;
    first.send(Ok(())).unwrap();
    assert_eq!(f.peer.accepted(second).await, ids[1]);
    assert_eq!(f.peer.accepted(duplicate).await, ids[1]);
    assert_eq!(f.peer.updates.last().unwrap()["messageId"], ids[1]);
    assert_eq!(
        f.peer.updates.iter().rev().nth(1).unwrap()["stopReason"],
        "end_turn"
    );
    let call = f.call().await;
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    call.send(Ok(())).unwrap();
    assert_eq!(f.peer.accepted(third).await, ids[2]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.peer.ended(3).await;
    let flow: Vec<_> = f
        .peer
        .updates
        .iter()
        .filter_map(|u| match u["sessionUpdate"].as_str()? {
            "user_message" => Some(u["messageId"].as_str().unwrap()),
            "state_update" => Some(u["state"].as_str().unwrap()),
            _ => None,
        })
        .collect();
    assert_eq!(
        flow,
        [
            ids[0].as_str(),
            "running",
            "idle",
            &ids[1],
            "running",
            "idle",
            &ids[2],
            "running",
            "idle"
        ]
    );
    f.reconnect().await;
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    assert_eq!(f.inputs("main", 3).await, ids);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_one_request_leaves_the_first_turn_running() {
    let mut f = Fixture::start().await;
    let first = f.hold().await;
    let req = f.send("withdraw").await;
    let dup = f.send("withdraw").await;
    let ids = f.inputs("main", 2).await;
    f.peer.ok("session/list", json!({})).await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":dup}))
        .await;
    for r in [req, dup] {
        assert_eq!(f.peer.reply(r).await["error"]["code"], -32800);
    }
    assert!(f.session().state("main").unwrap().running);
    first.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    let retry = f.send("withdraw").await;
    let accepted = f.peer.accepted(retry).await;
    assert_ne!(accepted, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.peer.ended(2).await;
    f.reconnect().await;
    let again = f.send("withdraw").await;
    assert_eq!(f.peer.accepted(again).await, accepted);
    assert_eq!(f.inputs("main", 3).await.len(), 3);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_cancel_does_not_cover_a_following_retry() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let old = f.send("again").await;
    let ids = f.inputs("main", 2).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let retry = f.send("again").await;
    assert_eq!(f.peer.reply(old).await["error"]["code"], -32800);
    settled("first model cancelled", first.closed()).await;
    assert_ne!(f.peer.accepted(retry).await, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.peer.ended(2).await;
    let reasons: Vec<_> = f
        .peer
        .updates
        .iter()
        .filter_map(|u| u["stopReason"].as_str())
        .collect();
    assert_eq!(reasons, ["cancelled", "end_turn"]);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_withdraws_before_unloading() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let old = f.send("again").await;
    let ids = f.inputs("main", 2).await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    assert_eq!(f.peer.reply(old).await["error"]["code"], -32800);
    assert_eq!(f.peer.reply(close).await["result"], json!({}));
    settled("first model cancelled", first.closed()).await;
    f.restart().await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind,EventKind::InputDeleted(d) if d.input_id==ids[1]))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind,EventKind::InputApplied(d) if d.input_id==ids[1]))
    );
    let retry = f.send("again").await;
    assert_ne!(f.peer.accepted(retry).await, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.peer.ended(1).await;
    assert!(f.peer.updates.iter().any(|u| u["stopReason"] == "end_turn"));
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_distinguishes_applied_and_withdrawn_keys_on_an_ended_branch() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let mut native = Client::new_version(f.server(), false, 3).await;
    let session = f.session();
    let branch=native.rpc("session.branch_create",json!({"sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"branch"})).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let target = |branch: &str| json!({"sessionId":session.id(),"branchId":branch});
    assert_ok(
        &native
            .rpc("session.branch_set_default", target(child))
            .await,
    );
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let a = f.send("accepted").await;
    let mid = f.peer.accepted(a).await;
    let call = f.call().await;
    let b = f.send("withdrawn").await;
    let ids = f.inputs(child, 2).await;
    assert!(ids.contains(&mid));
    f.peer
        .notify("$/cancel_request", json!({"requestId":b}))
        .await;
    assert_eq!(f.peer.reply(b).await["error"]["code"], -32800);
    f.model.1.store(false, Ordering::SeqCst);
    call.send(Ok(())).unwrap();
    session.idle(child).await.unwrap();
    f.peer.ended(1).await;
    assert_ok(
        &native
            .rpc("session.branch_set_default", target("main"))
            .await,
    );
    assert_ok(&native.rpc("session.branch_end", target(child)).await);
    drop((native, session));
    f = f.cold_restart().await;
    let retry = f.send("accepted").await;
    assert_eq!(f.peer.accepted(retry).await, mid);
    let retry = f.send("withdrawn").await;
    let new = f.peer.accepted(retry).await;
    assert!(!ids.contains(&new));
    f.session().idle("main").await.unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.inputs("main", 1).await, [new]);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inserted_turns_report_one_terminal_reason_including_model_errors() {
    use dim_agent_capabilities::host::ModelFailureFacts;
    use dim_agent_types::ModelFailureKind;
    let mut f = Fixture::start().await;
    for (key, reason, code) in [
        ("ok", "end_turn", 0),
        ("failure", "error", -32603),
        ("auth", "error", -32000),
        ("stop", "cancelled", 0),
    ] {
        let request = f.send(key).await;
        let mid = f.peer.accepted(request).await;
        let mut call = f.call().await;
        match key {
            "ok" => call.send(Ok(())).unwrap(),
            "stop" => {
                f.peer
                    .notify("session/cancel", json!({"sessionId":f.id}))
                    .await;
                settled("cancelled call", call.closed()).await;
            }
            _ => {
                let mut error = HostError::failed("model rejected this turn");
                if key == "auth"
                    && let HostError::Failed { model, .. } = &mut error
                {
                    *model = Some(Box::new(ModelFailureFacts {
                        kind: ModelFailureKind::AuthRejected,
                        http_rejection: true,
                        status: Some(401),
                        ..ModelFailureFacts::unknown(None)
                    }));
                }
                call.send(Err(error)).unwrap();
            }
        }
        f.peer.ended(1).await;
        f.session().idle("main").await.unwrap();
        f.peer.ok("session/list", json!({})).await;
        let updates = std::mem::take(&mut f.peer.updates);
        let states: Vec<_> = updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "state_update")
            .collect();
        assert_eq!(states.len(), 2, "{updates:?}");
        assert_eq!(states[0]["state"], "running");
        assert_eq!(states[1]["state"], "idle");
        assert_eq!(states[1]["stopReason"], reason);
        assert!(states.iter().all(|u| u["background"] == json!([])));
        if code != 0 {
            assert_eq!(states[1]["error"]["code"], code);
        }
        let echoes: Vec<_> = updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "user_message")
            .collect();
        assert_eq!(echoes.len(), 1);
        assert_eq!(echoes[0]["messageId"], mid);
        assert_eq!(echoes[0]["content"][0]["text"], key);
        if key == "ok" {
            let text: String = updates
                .iter()
                .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
                .filter_map(|u| u["content"]["text"].as_str())
                .collect();
            assert!(text.contains(key), "{updates:?}");
        }
    }
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_tool_updates_precede_complete_snapshots_across_idle() {
    use dim_agent_types::{ExecEndedData, ExecStartedData, ExecStatus};
    let mut f = Fixture::start().await;
    let call = f.hold().await;
    let line = f.session().line_of("main").unwrap();
    let append = |kind: EventKind| line.timeline().append(kind.into()).unwrap();
    append(EventKind::ExecStarted(ExecStartedData {
        task_id: "task".into(),
        description: "build".into(),
        turn_id: "turn".into(),
        request_id: "request".into(),
        call_id: "call".into(),
        output_path: String::new(),
        env: None,
        title: None,
    }));
    f.peer
        .wait_update(|u| u["background"][0]["type"] == "tool_call")
        .await;
    call.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    append(EventKind::ExecEnded(ExecEndedData {
        task_id: "task".into(),
        status: ExecStatus::Completed,
        result: ToolResult::text("done"),
    }));
    f.peer
        .wait_update(|u| u["state"] == "idle" && u["background"] == json!([]))
        .await;
    let flow: Vec<_> = f
        .peer
        .updates
        .iter()
        .filter(|u| {
            matches!(
                u["sessionUpdate"].as_str(),
                Some("state_update" | "tool_call_update")
            )
        })
        .collect();
    assert_eq!(flow.len(), 6, "{flow:?}");
    assert_eq!(flow[0]["state"], "running");
    assert_eq!(flow[1]["status"], "in_progress");
    assert_eq!(
        flow[2]["background"][0]["toolCallId"],
        flow[1]["toolCallId"]
    );
    assert_eq!(flow[3]["stopReason"], "end_turn");
    assert_eq!(flow[3]["background"], flow[2]["background"]);
    assert_eq!(flow[4]["status"], "completed");
    assert_eq!(flow[4]["toolCallId"], flow[1]["toolCallId"]);
    assert!(flow[5].get("stopReason").is_none());
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_commands_are_immediate_and_their_keys_expire_on_disconnect() {
    let mut f = Fixture::start().await;
    let usage = |id: &str, key: &str| json!({"sessionId":id,"idempotencyKey":key,"prompt":[{"type":"text","text":"/usage"}]});
    let first = f.peer.send("session/prompt", usage(&f.id, "quota")).await;
    let mid = f.peer.accepted(first).await;
    assert_eq!(f.peer.updates.len(), 1);
    assert_eq!(f.peer.updates[0]["messageId"], mid);
    f.peer.ended(1).await;
    let frames = std::mem::take(&mut f.peer.updates);
    assert_eq!(frames.len(), 4, "{frames:?}");
    assert_eq!(frames[0]["sessionUpdate"], "user_message");
    assert_eq!(frames[1]["state"], "running");
    assert_eq!(frames[2]["sessionUpdate"], "agent_message");
    assert_eq!(frames[3]["stopReason"], "end_turn");
    let again = f.peer.ok("session/prompt", usage(&f.id, "quota")).await;
    assert_eq!(again["messageId"], mid);
    assert!(f.peer.updates.is_empty());
    let call = f.hold().await;
    let queued = f.send("waiting").await;
    let ids = f.inputs("main", 2).await;
    let a = f.peer.send("session/prompt", usage(&f.id, "a")).await;
    let b = f.peer.send("session/prompt", usage(&f.id, "b")).await;
    assert_ne!(f.peer.accepted(a).await, f.peer.accepted(b).await);
    while f
        .peer
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message")
        .count()
        < 2
    {
        let frame = f.peer.read().await;
        f.peer.update(frame);
    }
    assert!(!f.peer.updates.iter().any(|u| u["state"] == "idle"));
    call.send(Ok(())).unwrap();
    assert_eq!(f.peer.accepted(queued).await, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(2).await;
    f = f.cold_restart().await;
    let new = f.peer.ok("session/prompt", usage(&f.id, "quota")).await;
    assert_ne!(new["messageId"], mid);
    f.peer.ended(1).await;
    assert_eq!(f.inputs("main", 2).await, ids);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creator_retries_another_gateways_key_across_default_branches() {
    for moved in [true, false] {
        let mut f = Fixture::start().await;
        f.model.1.store(false, Ordering::SeqCst);
        let mut native = Client::new_version(f.server(), false, 3).await;
        let session = f.session();
        let target = |branch: &str| json!({"sessionId":session.id(),"branchId":branch});
        if moved {
            let result=native.rpc("session.branch_create",json!({"sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"branch"})).await;
            let child = result["result"]["branch"]["branchId"].as_str().unwrap();
            session.idle(child).await.unwrap();
            assert_ok(
                &native
                    .rpc("session.branch_set_default", target(child))
                    .await,
            );
        }
        let mut other = Peer::connect(f.server()).await;
        other.initialize().await;
        other
            .ok("_test/attach", json!({"sessionId":f.id,"cwd":f.store.0}))
            .await;
        let original = other.ok("session/prompt", prompt(&f.id, "shared")).await;
        other.ended(1).await;
        other.finish().await;
        if moved {
            assert_ok(
                &native
                    .rpc("session.branch_set_default", target("main"))
                    .await,
            );
        } else {
            f.peer.ended(1).await;
        }
        let retry = f.send("shared").await;
        let next = f.send("next").await;
        assert_eq!(f.peer.accepted(retry).await, original["messageId"]);
        let new = f.peer.accepted(next).await;
        f.peer.ended(if moved { 1 } else { 2 }).await;
        let inputs = f.inputs("main", 1).await;
        assert_eq!(inputs.last(), Some(&new));
        assert_eq!(inputs.len(), if moved { 1 } else { 2 });
        f.finish().await;
    }
}

async fn cross_connection(before: bool) {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let mut native = Client::new_version(f.server(), false, 3).await;
    let session = f.session();
    let result=native.rpc("session.branch_create",json!({"sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"branch"})).await;
    let child = result["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let target = json!({"sessionId":f.id,"branchId":child});
    if before {
        assert_ok(
            &native
                .rpc("session.branch_set_default", target.clone())
                .await,
        );
    }
    let mut other = Peer::connect(f.server()).await;
    other.initialize().await;
    other
        .ok("_test/attach", json!({"sessionId":f.id,"cwd":f.store.0}))
        .await;
    let initial = f.inputs("main", 0).await.len() + f.inputs(child, 0).await.len();
    let (paused, release) = dim_acp::lookup_gate::install(f.id.clone());
    let k = f.send("cross").await;
    settled("first lookup", paused).await.unwrap();
    let l = f.send("later").await;
    let original = other.ok("session/prompt", prompt(&f.id, "cross")).await;
    other.ended(1).await;
    other.finish().await;
    if !before {
        f.peer.ended(1).await;
        assert_ok(&native.rpc("session.branch_set_default", target).await);
    }
    release.send(()).unwrap();
    let answer = f.peer.accepted(k).await;
    assert_eq!(answer, original["messageId"]);
    f.peer.accepted(l).await;
    f.peer.ended(if before { 1 } else { 2 }).await;
    session.idle(child).await.unwrap();
    let total = f.inputs("main", 0).await.len() + f.inputs(child, 1).await.len();
    assert_eq!(total, initial + 2);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_connection_move_after_lookup() {
    cross_connection(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_connection_move_before_lookup() {
    cross_connection(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_close_preserves_the_pending_delete() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(f.server(), false, 3).await;
    let (paused, release) = dim_acp::lookup_gate::install(f.id.clone());
    let pending = f.send("pending").await;
    settled("lookup", paused).await.unwrap();
    let one = f
        .peer
        .send("session/delete", json!({"sessionId":f.id}))
        .await;
    let two = f
        .peer
        .send("session/delete", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(f.store.rows(&f.id).iter().any(|(_, count)| *count > 0));
    assert_ok(&native.rpc("session.close", json!({"sessionId":f.id})).await);
    let prompt = f.peer.reply(pending).await;
    assert_eq!(f.peer.reply(one).await["result"], json!({}));
    assert_eq!(f.peer.reply(two).await["result"], json!({}));
    release.send(()).unwrap();
    f.peer.ok("session/list", json!({})).await;
    let rows = f.store.rows(&f.id);
    assert!(rows.iter().all(|(_, count)| *count == 0), "{rows:?}");
    assert_eq!(prompt["error"]["data"]["code"], "daemon_unavailable");
    f.finish().await;
}

#[tokio::test]
async fn joining_manual_compaction_finishes_once_and_allows_more_prompts() {
    let gate = Arc::new(super::super::branch_context::CompactionGate::default());
    let server = super::super::branch_context::launch_context(Some(gate.clone())).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-");
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    for n in 1..=3 {
        peer.ok(
            "session/prompt",
            prompt(id, &format!("{}-{n}", "hello ".repeat(24))),
        )
        .await;
        peer.ended(n).await;
    }
    peer.updates.clear();
    let mut native = Client::new_version(&server, false, 3).await;
    let args = json!({"sessionId":id,"branchId":"main"});
    let call = tokio::spawn(async move { native.rpc("session.context.compact", args).await });
    settled("compaction started", gate.ready.notified()).await;
    peer.wait_update(|u| u["state"] == "running").await;
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    peer.ok("session/list", json!({})).await;
    gate.proceed.notify_one();
    assert_eq!(call.await.unwrap()["result"]["status"], "completed");
    let session = server.agent().unwrap().get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ContextCompact(_)))
            .count(),
        1
    );
    tokio::time::timeout(Duration::from_secs(3), peer.ended(1))
        .await
        .unwrap();
    peer.notify("session/cancel", json!({"sessionId":id})).await;
    peer.ok("session/prompt", prompt(id, "later")).await;
    peer.ended(2).await;
    peer.ok("session/close", json!({"sessionId":id})).await;
    let states: Vec<_> = peer
        .updates
        .iter()
        .filter_map(|u| u["state"].as_str())
        .collect();
    assert_eq!(states, ["running", "idle", "running", "idle"]);
    assert!(
        peer.updates
            .iter()
            .filter_map(|u| u.get("stopReason"))
            .all(|r| r == "end_turn")
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_during_manual_compaction_reports_a_single_cancelled_end() {
    let gate = Arc::new(super::super::branch_context::CompactionGate::default());
    let server = super::super::branch_context::launch_context(Some(gate.clone())).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-");
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    peer.ok("session/prompt", prompt(id, "hello")).await;
    peer.ended(1).await;
    peer.updates.clear();
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    settled("compaction started", gate.ready.notified()).await;
    peer.ok("session/close", json!({"sessionId":id})).await;
    let states: Vec<_> = peer
        .updates
        .iter()
        .filter(|u| u["state"].is_string())
        .collect();
    assert_eq!(states.len(), 2, "{states:?}");
    assert_eq!(states[0]["state"], "running");
    assert_eq!(states[1]["state"], "idle");
    assert_eq!(states[1]["stopReason"], "cancelled");
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn pause_shared_prompt(f: &mut Fixture) -> (Peer, u64, oneshot::Sender<()>) {
    let mut other = Peer::connect(f.server()).await;
    other.initialize().await;
    other
        .ok("_test/attach", json!({"sessionId":f.id,"cwd":f.store.0}))
        .await;
    let (paused, release) = dim_acp::lookup_gate::install(f.id.clone());
    let pending = f.send("shared").await;
    settled("empty lookup", paused).await.unwrap();
    (other, pending, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_after_another_client_released_the_key_returns_its_id() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
    let inserted = other.ok("session/prompt", prompt(&f.id, "shared")).await;
    other.ended(1).await;
    f.peer.ended(1).await;
    f.cancel_idle().await;
    f.peer.ok("session/list", json!({})).await;
    release.send(()).unwrap();
    let reply = f.peer.reply(pending).await;
    let retry = f.send("shared").await;
    let id = f.peer.accepted(retry).await;
    assert_eq!(f.inputs("main", 1).await, std::slice::from_ref(&id));
    assert_eq!(id, inserted["messageId"]);
    other.finish().await;
    f.finish().await;
    assert_eq!(reply["result"]["messageId"], id, "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_after_another_client_queued_the_key_withdraws_it_for_both() {
    let mut f = Fixture::start().await;
    let first = f.hold().await;
    let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
    let second = other.send("session/prompt", prompt(&f.id, "shared")).await;
    f.inputs("main", 2).await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":pending}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    release.send(()).unwrap();
    assert_eq!(f.peer.reply(pending).await["error"]["code"], -32800);
    first.send(Ok(())).unwrap();
    let reply = other.reply(second).await;
    assert_eq!(reply["error"]["code"], -32800, "{reply}");
    f.session().idle("main").await.unwrap();
    f.peer.ended(1).await;
    other.ended(1).await;
    assert!(f.calls.try_recv().is_err());
    other.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_retry_leaves_another_clients_later_turn_running() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
    let original = other.ok("session/prompt", prompt(&f.id, "shared")).await;
    other.ended(1).await;
    f.peer.ended(1).await;
    f.cancel_idle().await;
    f.peer.ok("session/list", json!({})).await;
    f.model.1.store(true, Ordering::SeqCst);
    other.ok("session/prompt", prompt(&f.id, "later")).await;
    let later = f.call().await;
    release.send(()).unwrap();
    assert_eq!(f.peer.accepted(pending).await, original["messageId"]);
    f.peer.ok("session/prompt", prompt(&f.id, "/usage")).await;
    later
        .send(Ok(()))
        .expect("the cancelled retry stopped an unrelated turn");
    other.ended(2).await;
    f.peer.ended(2).await;
    assert_eq!(
        other
            .updates
            .iter()
            .filter_map(|u| u["stopReason"].as_str())
            .collect::<Vec<_>>(),
        ["end_turn", "end_turn"]
    );
    other.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_retry_after_steer_leaves_the_next_turn_running() {
    for cancel_retry in [false, true] {
        let mut f = Fixture::start().await;
        let mut native = Client::new_version(f.server(), false, 3).await;
        let mut params = create(json!(["wait"]));
        params["cwd"] = json!(f.store.0);
        let created = native.rpc("session.create", params).await;
        assert_ok(&created);
        f.id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        f.attach().await;
        f.model.1.store(false, Ordering::SeqCst);
        let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
        other
            .ok(
                "session/prompt",
                prompt(&f.id, r#"tool:wait {"millis":15000}"#),
            )
            .await;
        let session = f.session();
        let events = || branch_events(&session, "main", ..);
        let mut dispatched = session.dispatch_watch("main").unwrap();
        settled("wait tool call", async {
            while !events()
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, EventKind::ToolCall(_)))
            {
                dispatched.changed().await.unwrap();
            }
        })
        .await;
        let shared = other.send("session/prompt", prompt(&f.id, "shared")).await;
        let inputs = f.inputs("main", 2).await;
        let steer = json!({
            "sessionId":f.id, "branchId":"main", "inputId":inputs[1],
            "steer":{"content":[{"type":"text","text":"shared"}]}
        });
        let steered = native.rpc("session.input.withdraw", steer).await;
        assert_ok(&steered);
        let mid = other.accepted(shared).await;
        assert_eq!(steered["result"]["steer"]["inputId"], mid);
        f.peer.wait_update(|u| u["messageId"] == mid).await;

        if cancel_retry {
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
        } else {
            assert_ok(
                &native
                    .rpc("session.stop", json!({"sessionId":f.id, "branchId":"main"}))
                    .await,
            );
        }
        other.ended(1).await;
        f.peer.ended(1).await;
        let history = events().await.unwrap();
        assert!(
            history
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputApplied(d) if d.input_id == mid))
        );
        assert!(
            !history
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == mid))
        );
        release.send(()).unwrap();
        assert_eq!(f.peer.accepted(pending).await, mid);
        f.model.1.store(true, Ordering::SeqCst);
        other.ok("session/prompt", prompt(&f.id, "later")).await;
        tokio::select! {
            reply = f.call() => {
                f.peer.ok("session/prompt", prompt(&f.id, "/usage")).await;
                let _ = reply.send(Ok(()));
            }
            () = other.ended(2) => {}
        }
        other.ended(2).await;
        f.peer.ended(2).await;
        let reasons: Vec<_> = other
            .updates
            .iter()
            .filter_map(|u| u["stopReason"].as_str())
            .collect();
        let history = events().await.unwrap();
        assert!(
            history
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == mid))
        );
        assert_eq!(reasons, ["cancelled", "end_turn"]);
        other.finish().await;
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_retry_does_not_stop_a_later_release_after_a_redirect() {
    for redirect in [false, true] {
        let mut f = Fixture::start().await;
        let session = f.session();
        let mut native = Client::new_version(f.server(), false, 3).await;
        let child = if redirect {
            f.model.1.store(false, Ordering::SeqCst);
            let branch = json!({
                "sessionId":f.id,"parentBranchId":"main",
                "at":session.sequence("main").unwrap(),"prompt":"branch"
            });
            let result = native.rpc("session.branch_create", branch).await;
            assert_ok(&result);
            let id = result["result"]["branch"]["branchId"]
                .as_str()
                .unwrap()
                .to_owned();
            session.idle(&id).await.unwrap();
            f.model.1.store(true, Ordering::SeqCst);
            Some(id)
        } else {
            None
        };
        let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
        f.cancel_idle().await;
        f.peer.ok("session/list", json!({})).await;
        let shared = other.ok("session/prompt", prompt(&f.id, "shared")).await;
        let model = f.call().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        if let Some(branch) = &child {
            let params = json!({"sessionId":f.id,"branchId":branch});
            assert_ok(&native.rpc("session.branch_set_default", params).await);
        }
        release.send(()).unwrap();
        assert_eq!(f.peer.accepted(pending).await, shared["messageId"]);
        if let Some(branch) = child {
            f.peer.ok("session/prompt", prompt(&f.id, "next")).await;
            f.call().await.send(Ok(())).expect("new branch stopped");
            session.idle(&branch).await.unwrap();
        }
        f.peer.ok("session/list", json!({})).await;
        model.send(Ok(())).expect("late release stopped");
        f.peer.ended(if redirect { 2 } else { 1 }).await;
        other.ended(1).await;
        assert_eq!(
            other.updates.iter().find_map(|u| u["stopReason"].as_str()),
            Some("end_turn")
        );
        other.finish().await;
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_retry_on_another_branch_does_not_stop_the_child() {
    for twice in [false, true] {
        let mut f = Fixture::start().await;
        let session = f.session();
        let mut native = Client::new_version(f.server(), false, 3).await;
        f.model.1.store(false, Ordering::SeqCst);
        let branch = json!({
            "sessionId":f.id,"parentBranchId":"main",
            "at":session.sequence("main").unwrap(),"prompt":"branch"
        });
        let result = native.rpc("session.branch_create", branch).await;
        assert_ok(&result);
        let child = result["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        session.idle(&child).await.unwrap();
        f.model.1.store(true, Ordering::SeqCst);
        let target = |branch: &str| json!({"sessionId":session.id(),"branchId":branch});
        assert_ok(
            &native
                .rpc("session.branch_set_default", target(&child))
                .await,
        );
        let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
        f.cancel_idle().await;
        f.peer.ok("session/list", json!({})).await;
        let shared = other.ok("session/prompt", prompt(&f.id, "shared")).await;
        let work = f.call().await;
        assert_ok(
            &native
                .rpc("session.branch_set_default", target("main"))
                .await,
        );
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":f.id,"branchId":"main","text":"independent"}),
                )
                .await,
        );
        let mut separate = f.call().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        if twice {
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
        } else {
            assert_ok(&native.rpc("session.stop", target("main")).await);
        }
        tokio::time::timeout(Duration::from_secs(5), separate.closed())
            .await
            .expect("main did not stop");
        f.peer.ended(1).await;
        release.send(()).unwrap();
        assert_eq!(f.peer.accepted(pending).await, shared["messageId"]);
        f.peer.ok("session/list", json!({})).await;
        work.send(Ok(()))
            .expect("child stopped by cancellation on main");
        other.ended(1).await;
        let reason = other
            .updates
            .iter()
            .find_map(|u| u["stopReason"].as_str())
            .unwrap()
            .to_owned();
        let trace = branch_events(&session, &child, ..).await.unwrap();
        let stopped = trace
            .iter()
            .filter(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
            .count();
        assert_eq!(reason, "end_turn");
        assert_eq!(stopped, 0);
        other.finish().await;
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_cancel_after_append_preserves_the_next_model_error() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(f.server(), false, 3).await;
    let added = native
        .rpc(
            "session.submit",
            json!({"sessionId":f.id,"branchId":"main","mode":"append","text":"note"}),
        )
        .await;
    assert_ok(&added);
    f.peer
        .wait_update(|u| u["sessionUpdate"] == "user_message")
        .await;
    f.cancel_idle().await;
    let next = f.send("later").await;
    f.peer.accepted(next).await;
    f.call()
        .await
        .send(Err(HostError::failed("unexpected real error")))
        .unwrap();
    f.peer.ended(1).await;
    let idle = f
        .peer
        .updates
        .iter()
        .find(|u| u["state"] == "idle")
        .unwrap();
    assert_eq!(idle["stopReason"], "error", "{idle}");
    assert_eq!(idle["error"]["message"], "unexpected real error");
    f.finish().await;
}

impl Peer {
    async fn interactive(
        server: &RunningServer,
        native: &mut Client,
        create: Value,
        elicitation: Value,
    ) -> (Self, String) {
        let cwd = create["cwd"].clone();
        let created = native.rpc("session.create", create).await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
        let mut peer = Self::connect(server).await;
        peer.ok(
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"test","version":"1"},
            "capabilities":{"elicitation":elicitation}}),
        )
        .await;
        peer.ok("_test/attach", json!({"sessionId":id,"cwd":cwd}))
            .await;
        (peer, id)
    }

    async fn interactions<const N: usize>(
        &mut self,
        id: &str,
        text: &str,
        method: &str,
    ) -> [Value; N] {
        self.updates.clear();
        let prompt_id = self.send("session/prompt", prompt(id, text)).await;
        let mut accepted = false;
        let mut requests = Vec::new();
        while !accepted || requests.len() < N {
            let frame = self.read().await;
            if frame["method"] == method {
                assert_eq!(frame["params"]["sessionId"], id);
                requests.push(frame);
            } else if frame.get("method").is_none() {
                assert_eq!(frame["id"], prompt_id);
                assert!(frame["result"]["messageId"].is_string(), "{frame}");
                accepted = true;
            } else {
                self.update(frame);
            }
        }
        self.wait_update(|u| u["state"] == "requires_action").await;
        requests.try_into().unwrap()
    }

    async fn answer_interaction(&mut self, request: &Value, result: Value) {
        let frame = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    fn states(&self) -> Vec<&str> {
        self.updates
            .iter()
            .filter_map(|u| u["state"].as_str())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_permission_and_form_answers_reach_the_tool_and_the_next_model_request() {
    let store = super::super::deletion::Store::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let (server, _) = launch_with(
        Arc::new(ConfirmTool {
            calls: calls.clone(),
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        store.config(),
        dim_agent_questions::install,
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut create = create(json!(["confirm", "ask_user"]));
    create["cwd"] = json!(store.0);
    create["interactive"] = json!(true);
    create["permissionPolicy"] = json!({"preset":"workspace-write","allowedTools":["ask_user"]});
    let (mut peer, id) = Peer::interactive(&server, &mut native, create, json!({"form":{}})).await;
    let questions = json!({"questions":[
        {"question":"One?","options":[{"label":"A"},{"label":"B"}],"allowCustom":false},
        {"question":"Many?","multiSelect":true,"options":[{"label":"C"},{"label":"D"}]},
        {"question":"Other?","options":[{"label":"E"},{"label":"F"}]}
    ]});
    for (text, method, result, expected) in [
        (
            "tool:confirm {}".to_owned(),
            "session/request_permission",
            json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
            "confirmed",
        ),
        (
            format!("tool:ask_user {questions}"),
            "elicitation/create",
            json!({"action":"accept","content":{"q0":"B","q1":["C","D"],"custom2":"typed"}}),
            "User answered:\n1. One?\n   -> B\n2. Many?\n   -> C, D\n3. Other?\n   -> (custom) typed",
        ),
    ] {
        let [interaction] = peer.interactions(&id, &text, method).await;
        let session = server.agent().unwrap().get_session(&id).unwrap();
        let events = branch_events(&session, "main", ..).await.unwrap();
        let call = events
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::ToolCall(batch) => {
                    Some(json!(["main", batch.request_id, batch.calls[0].id]).to_string())
                }
                _ => None,
            })
            .unwrap();
        let params = &interaction["params"];
        if method == "session/request_permission" {
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(params["subject"]["toolCall"]["toolCallId"], call);
        } else {
            assert_eq!(params["toolCallId"], call);
        }
        peer.answer_interaction(&interaction, result).await;
        peer.ended(1).await;
        assert_eq!(
            peer.states(),
            ["running", "requires_action", "running", "idle"]
        );
        let output: String = peer
            .updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|u| u["content"]["text"].as_str())
            .collect();
        assert!(output.contains(expected), "{output:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
    peer.ok("session/close", json!({"sessionId":id})).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_subject_tracks_the_source_after_environment_and_shell_directory_changes() {
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin, workspace_tools::WorkspaceToolsConfig,
    };
    let store = super::super::deletion::Store::new();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            output_root: store.0.join("outputs"),
            boundary: None,
        },
        Default::default(),
    );
    defaults::mock_model_hosts(&mut builder);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    let socket = private_temp_dir("dim-cwd-");
    let server = serve(builder,ServerConfig{
        unix_path:Some(socket.path().join("server.sock")),
        platform_home:Some(store.0.join("home")),
        model_catalog:Some(Arc::new(dim_agent_aimux::AimuxModels::from_config(
            serde_json::from_value::<dim_agent_aimux::config::ModelConfigFile>(json!({
                "defaultModel":{"providerId":"local","modelId":"scripted"},
                "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1",
                "models":[{"id":"scripted","contextWindow":128000,
                    "maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
            })).unwrap()).unwrap())),
        session_defaults:dim_agent_runtime::SessionConfig{tools:None,..Default::default()},
        file_roots:vec![store.0.clone()],
        tool_modes:vec![dim_agent_types::ToolMode::Normal,dim_agent_types::ToolMode::Shell],
        ..store.config()
    }).await.unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    let cwd = store.0.join("local");
    std::fs::create_dir(&cwd).unwrap();
    let actual = cwd.join("nested");
    std::fs::create_dir(&actual).unwrap();
    for name in ["exec", "execute"] {
        let (mut peer, id) = Peer::interactive(
            &server,
            &mut native,
            json!({"cwd":cwd,"interactive":true,
            "toolMode":if name=="exec" {"normal"} else {"shell"},
            "permissionPolicy":{"preset":"workspace-write"}}),
            json!({}),
        )
        .await;
        let commands = if name == "exec" {
            assert_ok(
                &native
                    .rpc(
                        "session.env.attach",
                        json!({"sessionId":id,"target":"local","cwd":actual}),
                    )
                    .await,
            );
            vec!["pwd"]
        } else {
            vec!["cd nested", "pwd"]
        };
        for command in commands {
            let text = format!(
                "tool:{name} {}",
                json!({"command":command,"title":"Directory check"})
            );
            let [permission] = peer
                .interactions(&id, &text, "session/request_permission")
                .await;
            let notice = native.notice("approval.request").await;
            let source = &notice["params"]["source"];
            let tool_id = json!(["main", source["request_id"], source["call_id"]]).to_string();
            let subject = &permission["params"]["subject"];
            peer.answer_interaction(
                &permission,
                json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
            )
            .await;
            peer.ended(1).await;
            if command == "pwd" {
                let output: String = peer
                    .updates
                    .iter()
                    .filter_map(|u| u["content"]["text"].as_str())
                    .collect();
                assert!(output.contains(actual.to_str().unwrap()), "{output}");
            }
            assert_eq!(subject["type"], "tool_call", "{subject}");
            assert_eq!(subject["toolCall"]["toolCallId"], tool_id);
            assert_eq!(subject["toolCall"]["name"], name);
            assert_eq!(subject["toolCall"]["rawInput"]["command"], command);
            assert!(subject["toolCall"]["rawInput"].get("cwd").is_none());
            assert!(
                permission["params"]["description"]
                    .as_str()
                    .unwrap()
                    .contains(command)
            );
        }
        peer.ok("session/close", json!({"sessionId":id})).await;
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_url_only_client_sees_the_question_wait_until_another_client_answers() {
    let store = super::super::deletion::Store::new();
    let (server, _) = launch_with(
        Arc::new(MockTools),
        store.config(),
        dim_agent_questions::install,
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    let (mut peer, id) = Peer::interactive(
        &server,
        &mut native,
        json!({
            "cwd":store.0,"interactive":true,"tools":["ask_user"],
            "permissionPolicy":{"preset":"workspace-write","allowedTools":["ask_user"]}
        }),
        json!({"url":{}}),
    )
    .await;
    let questions =
        json!({"questions":[{"question":"Which?","options":[{"label":"A"},{"label":"B"}]}]});
    peer.ok(
        "session/prompt",
        prompt(&id, &format!("tool:ask_user {questions}")),
    )
    .await;
    let data = loop {
        let notice = native.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "step" && event["name"] == "tool-call" {
            break event["data"].clone();
        }
    };
    assert_ok(&native.rpc("session.question.respond",json!({
        "sessionId":id,"branchId":"main","requestId":data["request_id"],"callId":data["calls"][0]["id"],
        "answers":[{"questionId":"1","selected":["A"]}]
    })).await);
    peer.ended(1).await;
    assert_eq!(
        peer.states(),
        ["running", "requires_action", "running", "idle"]
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Default)]
struct TwoApprovals(AtomicBool);

impl ModelDriver for TwoApprovals {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        use dim_agent_capabilities::host::{ModelChunk, ModelStopReason};
        if self.0.swap(true, Ordering::SeqCst) {
            return defaults::adapters::EchoModel.invoke(request, connection, cancel);
        }
        let message_id = "pair".to_owned();
        let mut chunks = vec![Ok(ModelChunk::MessageStart {
            message_id: message_id.clone(),
        })];
        for id in ["one", "two"] {
            let call = ToolCall {
                id: id.into(),
                name: "confirm".into(),
                input: Default::default(),
            };
            chunks.push(Ok(ModelChunk::ToolStart {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            chunks.push(Ok(ModelChunk::ToolUse(call)));
        }
        chunks.push(Ok(ModelChunk::MessageStop {
            message_id,
            reason: ModelStopReason::ToolUse,
        }));
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

#[derive(Default)]
struct HeldTool {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl ToolDriver for HeldTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![dim_agent_capabilities::tool_registry::definition(
            "confirm",
            "Check",
            json!({"type":"object"}),
        )]
    }

    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            assert_eq!(call.id, "one");
            self.started.notify_one();
            self.release.notified().await;
            Ok(ToolResult::text("confirmed"))
        })
    }
}

struct PendingPair {
    store: super::super::deletion::Store,
    server: RunningServer,
    gate: Arc<HeldTool>,
    native: Client,
    peer: Peer,
    id: String,
    requests: [Value; 2],
    approvals: [Value; 2],
}

impl PendingPair {
    async fn start() -> Self {
        let store = super::super::deletion::Store::new();
        let gate = Arc::new(HeldTool::default());
        let (server, _) = launch_with_model(
            gate.clone(),
            Arc::new(TwoApprovals::default()),
            store.config(),
        )
        .await;
        let mut native = Client::new_version(&server, false, 3).await;
        let (mut peer, id) = Peer::interactive(
            &server,
            &mut native,
            json!({"cwd":store.0,"interactive":true,
            "tools":["confirm"],"permissionPolicy":{"preset":"workspace-write"}}),
            json!({}),
        )
        .await;
        let mut requests = peer
            .interactions::<2>(&id, "two calls", "session/request_permission")
            .await;
        let mut notices = [
            native.notice("approval.request").await,
            native.notice("approval.request").await,
        ];
        notices.sort_by_key(|n| n["params"]["source"]["call_id"].to_string());
        let [first, second] = notices.map(|n| n["params"].clone());
        let source = &first["source"];
        assert_eq!(source["call_id"], "one");
        let call_id = json!(["main", source["request_id"], source["call_id"]]).to_string();
        if requests[1]["params"]["subject"]["toolCall"]["toolCallId"] == call_id {
            requests.swap(0, 1);
        }
        assert_eq!(
            requests[0]["params"]["subject"]["toolCall"]["toolCallId"],
            call_id
        );
        assert_eq!(peer.states(), ["running", "requires_action"]);
        peer.updates.clear();

        Self {
            store,
            server,
            gate,
            native,
            peer,
            id,
            requests,
            approvals: [first, second],
        }
    }

    async fn respond(&mut self, index: usize, decision: &str) {
        let request = &self.approvals[index];
        let params = json!({
            "sessionId":self.id,"branchId":"main","requestId":request["requestId"],"decision":decision
        });
        assert_ok(&self.native.rpc("approval.respond", params).await);
    }

    async fn withdrawn(&mut self, index: usize) {
        loop {
            let frame = self.peer.read().await;
            if frame["method"] == "$/cancel_request" {
                assert_eq!(frame["params"]["requestId"], self.requests[index]["id"]);
                break;
            }
            self.peer.update(frame);
        }
    }

    async fn observe(&self, observer: &mut Peer) {
        observer.initialize().await;
        observer
            .ok(
                "_test/attach",
                json!({"sessionId":self.id,"cwd":self.store.0}),
            )
            .await;
        for _ in 0..2 {
            loop {
                let frame = observer.read().await;
                if frame["method"] == "session/request_permission" {
                    break;
                }
                observer.update(frame);
            }
        }
        observer
            .wait_update(|update| update["state"] == "requires_action")
            .await;
    }

    async fn finish_observed(mut self, mut observer: Peer) {
        for peer in [&mut self.peer, &mut observer] {
            loop {
                let frame = peer.read().await;
                if frame["method"] == "$/cancel_request" {
                    continue;
                }
                let idle = frame["params"]["update"]["state"] == "idle";
                peer.update(frame);
                if idle {
                    break;
                }
            }
        }
        observer.finish().await;
        self.finish().await;
    }

    async fn finish(self) {
        self.peer.finish().await;
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_accepted_permission_resumes_before_the_second_decision() {
    for (local, allow) in [(true, true), (false, true), (false, false)] {
        let mut pair = PendingPair::start().await;
        if local {
            pair.peer
                .answer_interaction(
                    &pair.requests[0],
                    json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
                )
                .await;
        } else {
            let decision = if allow { "allow" } else { "deny" };
            pair.respond(0, decision).await;
            let withdrawn = pair.peer.read().await;
            assert_eq!(withdrawn["method"], "$/cancel_request");
            assert_eq!(withdrawn["params"]["requestId"], pair.requests[0]["id"]);
        }
        if allow {
            settled("first tool starts", pair.gate.started.notified()).await;
        }
        pair.respond(1, "deny").await;
        pair.withdrawn(1).await;
        pair.gate.release.notify_one();
        if allow {
            assert_eq!(pair.peer.states(), ["running"]);
        } else {
            assert!(pair.peer.states().is_empty(), "{:?}", pair.peer.updates);
        }
        pair.peer.ended(1).await;
        assert_eq!(pair.peer.states(), ["running", "idle"]);
        pair.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_withdrawal_resumes_the_tool_before_its_result() {
    let mut pair = PendingPair::start().await;
    pair.respond(1, "deny").await;
    assert_eq!(pair.peer.read().await["method"], "$/cancel_request");
    let session = pair.server.agent().unwrap().get_session(&pair.id).unwrap();
    session
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::permission::Permission>())
        .unwrap()
        .update(
            0,
            serde_json::from_value(json!({"preset":"workspace-write","allowedTools":["confirm"]}))
                .unwrap(),
        )
        .await
        .unwrap();
    let ended = pair.native.notice("approval.cancelled").await;
    assert_eq!(ended["params"]["requestId"], pair.approvals[0]["requestId"]);
    settled("tool executing", pair.gate.started.notified()).await;
    pair.withdrawn(0).await;
    pair.peer.ok("session/list", json!({})).await;
    pair.gate.release.notify_one();
    assert_eq!(pair.peer.states(), ["running"]);
    pair.peer.ended(1).await;
    pair.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaching_during_two_approvals_tracks_the_first_tool_resuming() {
    let mut pair = PendingPair::start().await;
    let mut observer = Peer::connect(&pair.server).await;
    pair.observe(&mut observer).await;
    pair.respond(0, "allow").await;
    settled("tool executing", pair.gate.started.notified()).await;
    let withdrawn = observer.read().await;
    assert_eq!(withdrawn["method"], "$/cancel_request", "{withdrawn}");
    observer.ok("session/list", json!({})).await;
    pair.respond(1, "deny").await;
    pair.gate.release.notify_one();
    let during = observer.states();
    assert!(
        during.ends_with(&["requires_action", "running"]),
        "{during:?}"
    );
    pair.finish_observed(observer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_resumes_a_tool_approved_elsewhere_while_another_still_waits() {
    use std::os::unix::fs::PermissionsExt;
    let mut pair = PendingPair::start().await;
    let dir = private_temp_dir("acp-");
    let endpoint = dir.path().join("test.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = pair.server.unix_path.clone().unwrap();
    let (cut, offline) = oneshot::channel::<()>();
    let (resume, online) = oneshot::channel::<()>();
    let bridge = tokio::spawn(async move {
        {
            let (mut rx, _) = listener.accept().await.unwrap();
            let mut tx = UnixStream::connect(&server).await.unwrap();
            tokio::select! {
                _ = offline => {}
                _ = tokio::io::copy_bidirectional(&mut rx, &mut tx) => panic!("early EOF"),
            }
        }
        online.await.unwrap();
        let (mut rx, _) = listener.accept().await.unwrap();
        let mut tx = UnixStream::connect(&server).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut rx, &mut tx).await;
    });
    let mut observer = Peer::connect_endpoint(endpoint, None).await;
    pair.observe(&mut observer).await;
    observer.updates.clear();
    cut.send(()).unwrap();
    for _ in 0..2 {
        assert_eq!(observer.read().await["method"], "$/cancel_request");
    }
    pair.respond(0, "allow").await;
    settled(
        "first tool starts while disconnected",
        pair.gate.started.notified(),
    )
    .await;
    resume.send(()).unwrap();
    let reissued = loop {
        let frame = observer.read().await;
        if frame["method"] == "session/request_permission" {
            break frame;
        }
        observer.update(frame);
    };
    assert_eq!(
        reissued["params"]["subject"]["toolCall"]["toolCallId"],
        pair.requests[1]["params"]["subject"]["toolCall"]["toolCallId"]
    );
    observer.ok("session/list", json!({})).await;
    pair.respond(1, "deny").await;
    pair.gate.release.notify_one();
    assert_eq!(observer.states(), ["running"]);
    pair.finish_observed(observer).await;
    bridge.await.unwrap();
}
