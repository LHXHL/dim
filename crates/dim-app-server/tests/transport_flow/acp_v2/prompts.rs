mod archive;
mod compact_order;
mod fork;
mod output_order;
mod steering;
mod stops;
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
    server: RunningServer,
    peer: Peer,
    id: String,
}

fn prompt(id: &str, key: &str) -> Value {
    json!({"sessionId":id,"idempotencyKey":key,"prompt":[{"type":"text","text":key}]})
}

fn compaction_prompt(id: &str, n: usize, repeats: usize) -> Value {
    json!({"sessionId":id,"idempotencyKey":format!("seed-{n}"),
        "prompt":[{"type":"text","text":format!("{}-{n}", "hello ".repeat(repeats))}]})
}

impl Peer {
    async fn compaction_unavailable(&mut self) {
        self.wait_update(|u| {
            u["sessionUpdate"] == "compaction_update"
                && u["status"] == "failed"
                && u["error"] == "Context compaction is not available"
        })
        .await;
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
    async fn ended_after_message(&mut self, message: &str) {
        self.wait_update(|u| u["messageId"] == message).await;
        let previous = self
            .updates
            .iter()
            .take_while(|u| u["messageId"] != message)
            .filter(|u| u.get("stopReason").is_some())
            .count();
        self.ended(previous + 1).await;
        assert_eq!(self.updates.last().unwrap()["stopReason"], "end_turn");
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
        Self::start_with(|_| {}).await
    }
    async fn start_with(extra: impl FnOnce(&mut AgentBuilder)) -> Self {
        let store = super::super::deletion::Store::new();
        let (tx, calls) = mpsc::unbounded_channel();
        let model = Arc::new(Model(tx, AtomicBool::new(true)));
        let server = launch_inner_with_model(
            Arc::new(MockTools),
            Some(model.clone()),
            store.config(),
            dim_app_server::collaboration::install,
            extra,
        )
        .await
        .unwrap();
        let mut peer = Peer::connect(&server).await;
        peer.initialize().await;
        let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
        let id = opened["sessionId"].as_str().unwrap().to_owned();
        Self {
            store,
            model,
            calls,
            server,
            peer,
            id,
        }
    }
    fn session(&self) -> Session {
        self.server.agent().unwrap().get_session(&self.id).unwrap()
    }
    async fn reconnect(&mut self) {
        let mut peer = Peer::connect(&self.server).await;
        peer.initialize().await;
        std::mem::swap(&mut self.peer, &mut peer);
        peer.finish().await;
        self.attach().await;
    }
    async fn cold_restart(mut self) -> Self {
        self.peer.finish().await;
        let server = &self.server;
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
                "session/resume",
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
    async fn queue_behind_compaction(&mut self, branch: &str) {
        self.session()
            .line(branch)
            .unwrap()
            .service::<dim_agent_capabilities::agent_loop::AgentLoop>()
            .unwrap()
            .compact()
            .unwrap();
        let mut client = Client::new_version(&self.server, false, 3).await;
        let marker = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":self.id,"branchId":branch,"mode":"append","text":"after compact"
                }),
            )
            .await;
        assert_ok(&marker);
        let id = marker["result"]["event"]["id"].as_str().unwrap();
        self.peer.wait_update(|u| u["messageId"] == id).await;
    }
    async fn hold(&mut self) -> Reply {
        let first = self.send("first").await;
        self.peer.accepted(first).await;
        self.call().await
    }
    async fn cancel_idle(&mut self) {
        let session = self.session();
        let before = session.sequence("main").unwrap();
        self.peer
            .notify("session/cancel", json!({"sessionId":self.id}))
            .await;
        self.peer.ok("session/list", json!({})).await;
        assert!(
            !branch_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| event.sequence > before
                    && matches!(event.kind, EventKind::StopInterrupt(_)))
        );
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
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_prompt_stores_the_image_and_embedded_text_in_one_input() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let png = STANDARD.encode([
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 0, 0,
        3, 1, 1, 0, 201, 254, 146, 239, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ]);
    let home = tempfile::tempdir().unwrap();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig {
            target_home: Some(home.path().join("state")),
            ..Default::default()
        },
        dim_agent_attachments::install,
    )
    .await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    let reply = peer
        .ok(
            "session/prompt",
            json!({"sessionId":id,"prompt":[
                {"type":"image","mimeType":"image/png","data":png},
                {"type":"resource","resource":{"uri":"test://text","text":"inline"}}
            ]}),
        )
        .await;
    let message = reply["messageId"].as_str().unwrap();
    peer.ended_after_message(message).await;
    let session = agent.get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let event = events.iter().find(|e| e.id == message).unwrap();
    let EventKind::InputMessage(input) = &event.kind else {
        panic!("expected the submitted input");
    };
    let content = &input.user.as_ref().unwrap().content;
    assert_eq!(content.len(), 2);
    assert_eq!(content[1].text(), Some("test://text\ninline"));
    let dim_agent_types::ContentBlock::Image { source } = &content[0] else {
        panic!("expected an image");
    };
    assert_eq!(source.source_type, dim_agent_types::ImageSourceType::File);
    assert_eq!(source.media_type, "image/png");
    let mut client = Client::new_version(&server, false, 3).await;
    let read = client
        .rpc(
            "attachment.read",
            json!({"sessionId":id,"fileId":source.file_id,"offset":0}),
        )
        .await;
    assert_ok(&read);
    assert_eq!(read["result"]["data"], png);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_acknowledges_each_release_in_order() {
    let mut f = Fixture::start().await;
    for key in ["".to_owned(), "x".repeat(256)] {
        f.peer
            .error("session/prompt", prompt(&f.id, &key), -32602)
            .await;
    }
    let first = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let second = f.send("second").await;
    let duplicate = f.send("second").await;
    let third = f.send("third").await;
    let ids = f.inputs("main", 3).await;
    assert_eq!(ids.len(), 3);
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    for id in &ids[1..] {
        assert!(events.iter().any(|e| &e.id == id
            && matches!(&e.kind,
            EventKind::InputMessage(d) if d.mode == Some(dim_agent_types::InputMode::Steer))));
    }
    assert_eq!(f.peer.accepted(second).await, ids[1]);
    assert_eq!(f.peer.accepted(duplicate).await, ids[1]);
    assert_eq!(f.peer.accepted(third).await, ids[2]);
    assert!(
        !f.peer
            .updates
            .iter()
            .any(|u| u["messageId"] == ids[1] || u["messageId"] == ids[2])
    );
    first.send(Ok(())).unwrap();
    let call = f.call().await;
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    call.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.peer.ended(1).await;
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
    assert_eq!(flow, [ids[0].as_str(), "running", &ids[1], &ids[2], "idle"]);
    f.reconnect().await;
    let mut updates = f
        .peer
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] != "session_info_update");
    let state = updates.next().unwrap();
    assert_eq!(state["state"], "idle");
    assert!(state.get("stopReason").is_none());
    assert!(updates.next().is_none());
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    assert_eq!(f.inputs("main", 3).await, ids);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_one_request_leaves_the_first_turn_running() {
    let mut f = Fixture::start().await;
    let first = f.hold().await;
    f.queue_behind_compaction("main").await;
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
    f.queue_behind_compaction("main").await;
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
async fn close_withdraws_before_pipelined_resume() {
    check_withdrawal_after_close(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_withdrawal_survives_server_restart() {
    check_withdrawal_after_close(true).await;
}

async fn check_withdrawal_after_close(restart: bool) {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    f.queue_behind_compaction("main").await;
    let old = f.send("again").await;
    let ids = f.inputs("main", 2).await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    let reopen = if restart {
        None
    } else {
        let request = f.replay_request();
        Some(f.peer.send("session/resume", request).await)
    };
    assert_eq!(f.peer.reply(old).await["error"]["code"], -32800);
    assert_eq!(f.peer.reply(close).await["result"], json!({}));
    assert!(
        f.peer
            .updates
            .iter()
            .any(|u| u["stopReason"] == "cancelled")
    );
    f.peer.updates.clear();
    settled("first model cancelled", first.closed()).await;
    let reopen = match reopen {
        Some(request) => request,
        None => {
            f.peer.finish().await;
            f.server.shutdown();
            f.server.join().await.unwrap();
            (f.server, _) =
                launch_with_model(Arc::new(MockTools), f.model.clone(), f.store.config()).await;
            f.peer = Peer::connect(&f.server).await;
            f.peer.initialize().await;
            let request = f.replay_request();
            f.peer.send("session/resume", request).await
        }
    };
    assert!(f.peer.reply(reopen).await["result"].is_object());
    let replay = history(&f.peer.updates);
    assert!(replay.iter().any(|u| u["messageId"] == ids[0]));
    assert!(!replay.iter().any(|u| u["messageId"] == ids[1]));
    f.peer.updates.clear();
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
    let mut native = Client::new_version(&f.server, false, 3).await;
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
    let rejected = f.send("accepted").await;
    f.changed(rejected).await;
    f.reload().await;
    let a = f.send("accepted").await;
    let mid = f.peer.accepted(a).await;
    let call = f.call().await;
    f.queue_behind_compaction(child).await;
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
    f.peer.compaction_unavailable().await;
    let after_turn = f.peer.updates.len();
    assert_ok(
        &native
            .rpc("session.branch_set_default", target("main"))
            .await,
    );
    let reload_notice = |u: &Value| {
        u["sessionUpdate"] == "notice"
            && u["severity"] == "warning"
            && u["title"]
                == "The conversation changed elsewhere. Reload this session from the start to continue."
    };
    f.peer.wait_update(reload_notice).await;
    let (notice, earlier) = f.peer.updates[after_turn..]
        .split_last()
        .expect("switching back to main must send a reload notice");
    assert!(reload_notice(notice), "unexpected reload notice {notice}");
    for update in earlier {
        assert_eq!(
            update["sessionUpdate"], "usage_update",
            "unexpected update before the reload notice {update}"
        );
    }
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
    f.queue_behind_compaction("main").await;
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

impl Fixture {
    async fn reload(&mut self) {
        self.peer.ok("session/resume", self.replay_request()).await;
        self.peer.updates.clear();
    }

    async fn changed(&mut self, request: u64) {
        let reply = self.peer.reply(request).await;
        assert_eq!(reply["error"]["code"], -32001, "{reply}");
        assert_eq!(
            reply["error"]["data"],
            json!({"code":"conversation_changed","sessionId":self.id})
        );
    }

    fn replay_request(&self) -> Value {
        json!({"sessionId":self.id,"cwd":self.store.0,"replayFrom":{"type":"start"}})
    }
}

fn history(updates: &[Value]) -> &[Value] {
    let markers: Vec<_> = updates
        .iter()
        .enumerate()
        .filter(|(_, u)| u["sessionUpdate"] == "replay_complete")
        .collect();
    assert_eq!(markers.len(), 1);
    let cut = markers[0].0;
    assert!(updates[..cut].iter().all(|u| matches!(
        u["sessionUpdate"].as_str(),
        Some(
            "user_message"
                | "agent_message"
                | "agent_message_chunk"
                | "agent_thought"
                | "agent_thought_chunk"
                | "tool_call_update"
                | "compaction_update"
        )
    )));
    assert!(
        updates[cut + 1..]
            .iter()
            .any(|u| u["sessionUpdate"] == "state_update")
    );
    &updates[..cut]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_from_start_keeps_all_released_messages_across_display_pages_and_compaction() {
    use super::super::{
        deletion::Store,
        fork::{attachment_server, import_image},
    };
    use dim_agent_types::{InputMessageData, InputMode};
    let store = Store::new();
    let (server, agent) = attachment_server(&store).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
    let id = opened["sessionId"].as_str().unwrap();
    let replay = || json!({"sessionId":id,"cwd":store.0,"replayFrom":{"type":"start"}});
    let mut reader = Peer::connect(&server).await;
    reader.initialize().await;
    let mut invalid = replay();
    invalid["replayFrom"] = json!({"type":"_cursor","offset":1});
    reader.error("session/resume", invalid, -32602).await;
    assert!(reader.updates.is_empty());
    reader.ok("session/resume", replay()).await;
    assert!(history(&reader.updates).is_empty());
    reader.finish().await;

    let session = agent.get_session(id).unwrap();
    let line = session.line_of("main").unwrap();
    let timeline = line.timeline();
    let mut ids = Vec::new();
    for batch in 0..22 {
        let drafts = (0..25)
            .map(|i| {
                EventKind::InputMessage(InputMessageData::text(
                    format!("note-{}", batch * 25 + i),
                    Some(InputMode::Append),
                ))
                .into()
            })
            .collect();
        let added = timeline.append_batch(drafts).unwrap();
        ids.extend(added.iter().map(|event| event.id.clone()));
        session.idle("main").await.unwrap();
        peer.wait_update(|u| u["messageId"] == added.last().unwrap().id)
            .await;
    }
    let mut native = Client::new_version(&server, false, 4).await;
    let source = import_image(&mut native, id).await;
    let stored = native
        .rpc(
            "attachment.read",
            json!({
                "sessionId":id, "fileId":source["fileId"], "offset":0
            }),
        )
        .await;
    assert_ok(&stored);
    let png = stored["result"]["data"].as_str().unwrap();
    assert!(!png.is_empty());
    assert!(source["fileId"].is_string() && source.get("data").is_none());
    let picture = timeline
        .append(
            EventKind::InputMessage(
                serde_json::from_value(json!({
                    "user":{"content":[{"type":"image","source":source}]},"mode":"append"
                }))
                .unwrap(),
            )
            .into(),
        )
        .unwrap();
    session.idle("main").await.unwrap();
    peer.wait_update(|u| u["messageId"] == picture.id).await;
    let compact = serde_json::from_value(json!({
        "through":timeline.sequence(),"status":"completed","retain_from":picture.id,
        "replacement":[{"role":"user","content":"x".repeat(17*1024*1024)}],
        "strategy":"summary","diagnostics":{"reason":"auto","trigger":"threshold",
            "estimatedInputTokens":700000,"entriesReplaced":1,"modelCallCount":1,
            "durationMs":1,"strategy":{"kind":"summary"}},"context_baseline":[]
    }))
    .unwrap();
    timeline
        .append(EventKind::ContextCompaction(compact).into())
        .unwrap();
    session.idle("main").await.unwrap();
    let mut reader = Peer::connect(&server).await;
    reader.initialize().await;
    reader.ok("session/resume", replay()).await;
    let messages = history(&reader.updates);
    assert_eq!(messages.len(), ids.len() + 2);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(messages[i]["messageId"], *id);
        assert_eq!(messages[i]["content"][0]["text"], format!("note-{i}"));
    }
    assert_eq!(messages[ids.len()]["messageId"], picture.id);
    assert_eq!(messages[ids.len()]["content"][0]["data"], png);
    assert_eq!(
        messages[ids.len() + 1]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(messages[ids.len() + 1]["status"], "completed");
    reader.finish().await;

    let start = serde_json::from_value(json!({"trigger":"manual","strategy":"summary",
        "through":timeline.sequence(),"command":timeline.sequence()}))
    .unwrap();
    timeline
        .append(EventKind::ContextCompactionStart(start).into())
        .unwrap();
    for i in 0..31 {
        timeline
            .append(
                EventKind::InputMessage(InputMessageData::text(
                    format!("tail-{i}"),
                    Some(InputMode::Append),
                ))
                .into(),
            )
            .unwrap();
    }
    session.idle("main").await.unwrap();
    peer.wait_update(|u| u["content"][0]["text"] == "tail-30")
        .await;
    let mut reader = Peer::connect(&server).await;
    reader.initialize().await;
    reader
        .ok("session/resume", json!({"sessionId":id,"cwd":store.0}))
        .await;
    reader
        .updates
        .retain(|u| u["sessionUpdate"] != "session_info_update");
    assert_eq!(reader.updates.len(), 2, "{:?}", reader.updates);
    assert_eq!(reader.updates[0]["sessionUpdate"], "compaction_update");
    assert_eq!(reader.updates[0]["status"], "in_progress");
    assert_eq!(reader.updates[1]["sessionUpdate"], "state_update");
    assert_eq!(reader.updates[1]["state"], "running");
    reader.finish().await;
    drop((native, line, session));
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_on_a_child_excludes_later_parent_inputs_and_replaces_existing_output() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let first = f.send("root").await;
    let mid = f.peer.accepted(first).await;
    f.peer.ended(1).await;
    let session = f.session();
    session.idle("main").await.unwrap();
    let mut native = Client::new_version(&f.server, false, 3).await;
    let created = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":f.id,"parentBranchId":"main",
        "at":session.sequence("main").unwrap(),"prompt":"child"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let late = f.send("outside").await;
    let excluded = f.peer.accepted(late).await;
    f.peer.ended(2).await;
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":child}),
            )
            .await,
    );
    f.peer
        .wait_update(|u| {
            u["sessionUpdate"] == "notice"
                && u["severity"] == "warning"
                && u["title"] == "The conversation changed elsewhere. Reload this session from the start to continue."
        })
        .await;
    let mut reader = Peer::connect(&f.server).await;
    reader.initialize().await;
    let mut previous = None;
    for _ in 0..2 {
        reader.updates.clear();
        reader.ok("session/resume", f.replay_request()).await;
        let events = history(&reader.updates);
        assert_eq!(events[0]["messageId"], mid);
        assert!(events.iter().all(|u| u["messageId"] != excluded));
        assert!(events.iter().any(|u| u["sessionUpdate"] == "agent_message"));
        assert!(events.iter().any(|u|u["sessionUpdate"]=="user_message" && u["content"][0]["text"]=="child"));
        if let Some(old) = previous.replace(events.to_vec()) {
            assert_eq!(old, events);
        }
    }
    reader.finish().await;
    drop((native, session));
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_clients_work_remains_live_after_the_replay_marker() {
    let mut f = Fixture::start().await;
    let held = f.hold().await;
    let mut reader = Peer::connect(&f.server).await;
    reader.initialize().await;
    let request = reader.send("session/resume", f.replay_request()).await;
    reader
        .wait_update(|u| u["sessionUpdate"] == "user_message")
        .await;
    let turn = f.session().state("main").unwrap().turn_id.unwrap();
    let second = f.send("second").await;
    let ids = f.inputs("main", 2).await;
    assert_eq!(f.peer.accepted(second).await, ids[1]);
    held.send(Ok(())).unwrap();
    f.call().await.send(Ok(())).unwrap();
    assert!(reader.reply(request).await["result"].is_object());
    reader.ended(1).await;
    f.peer.ended(1).await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    let consumed = events
        .iter()
        .position(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == ids[1]))
        .unwrap();
    assert!(
        events[consumed + 1..]
            .iter()
            .any(|e| matches!(&e.kind,EventKind::ModelStart(d) if d.turn_id==turn))
    );
    for peer in [&f.peer, &reader] {
        assert_eq!(peer.states(), ["running", "idle"]);
    }
    let replayed = history(&reader.updates);
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0]["messageId"], ids[0]);
    for id in ids {
        assert_eq!(
            reader
                .updates
                .iter()
                .filter(|u| u["messageId"] == id)
                .count(),
            1
        );
    }
    let next = f.send("next").await;
    let next = f.peer.accepted(next).await;
    f.call().await.send(Ok(())).unwrap();
    for peer in [&mut f.peer, &mut reader] {
        peer.ended(2).await;
        assert_eq!(peer.states(), ["running", "idle", "running", "idle"]);
        assert_eq!(
            peer.updates
                .iter()
                .filter(|u| u["messageId"] == next)
                .count(),
            1
        );
    }
    reader.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creator_retries_another_gateways_key_across_default_branches() {
    for moved in [true, false] {
        let mut f = Fixture::start().await;
        f.model.1.store(false, Ordering::SeqCst);
        let mut native = Client::new_version(&f.server, false, 3).await;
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
        let mut other = Peer::connect(&f.server).await;
        other.initialize().await;
        other
            .ok("session/resume", json!({"sessionId":f.id,"cwd":f.store.0}))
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
        let next = if moved {
            f.changed(next).await;
            f.reload().await;
            f.send("next").await
        } else {
            next
        };
        let new = f.peer.accepted(next).await;
        f.peer.ended_after_message(&new).await;
        let inputs = f.inputs("main", 1).await;
        assert_eq!(inputs.last(), Some(&new));
        assert_eq!(inputs.len(), if moved { 1 } else { 2 });
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_close_after_steering_leaves_the_other_clients_turn_running() {
    let mut f = Fixture::start().await;
    let mut other = Peer::connect(&f.server).await;
    other.initialize().await;
    other
        .ok("session/resume", json!({"sessionId":f.id,"cwd":f.store.0}))
        .await;
    let first = f.hold().await;
    let session = f.session();
    let turn = session.state("main").unwrap().turn_id.unwrap();
    other.wait_update(|u| u["state"] == "running").await;
    let pending = other.send("session/prompt", prompt(&f.id, "later")).await;
    let inputs = f.inputs("main", 2).await;
    let mid = other.accepted(pending).await;
    assert_eq!(inputs[1], mid);
    let _ = first.send(Ok(()));
    let next = f.call().await;
    assert_eq!(session.state("main").unwrap().turn_id, Some(turn));
    assert!(
        branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == mid))
    );
    other.ok("session/close", json!({"sessionId":f.id})).await;
    next.send(Ok(()))
        .expect("steering client stopped the original turn");
    f.peer.ended(1).await;
    assert!(f.peer.updates.iter().any(|u| u["stopReason"] == "end_turn"));
    assert!(
        !branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    other.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_close_stops_the_openers_turn_with_an_appended_note() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    let id = json!({"sessionId":f.id});
    assert_ok(&native.rpc("session.attach", id.clone()).await);
    let added = native
        .rpc(
            "session.submit",
            json!({"sessionId":f.id,"branchId":"main","mode":"append","text":"note"}),
        )
        .await;
    assert_ok(&added);
    let note = added["result"]["event"]["id"].as_str().unwrap();
    f.peer.wait_update(|u| u["messageId"] == note).await;
    let request = f.send("first").await;
    let mine = f.peer.accepted(request).await;
    let mut held = f.call().await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    for input in [note, mine.as_str()] {
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == input)),
            "opening request did not consume {input}"
        );
    }
    f.peer.ok("session/close", id).await;
    settled("opener stopped its own turn", held.closed()).await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_preserves_shared_commands_and_only_stops_the_callers_turn() {
    use super::super::shell_input::Shell;
    let (tx, mut calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(false)));
    let mut shell = Shell::launch_with_model(
        json!({
            "tools":["exec"],"permissionPolicy":{"preset":"full-access"}
        }),
        model.clone(),
    )
    .await;
    let session = shell
        .server
        .agent()
        .unwrap()
        .get_session(&shell.sid)
        .unwrap();
    let id = json!({"sessionId":shell.sid});
    let target = json!({"sessionId":shell.sid,"branchId":"main"});
    let replay = json!({"sessionId":shell.sid,"cwd":shell.work,"replayFrom":{"type":"start"}});
    let native = &mut shell.client;
    assert_ok(&native.rpc("session.attach", id.clone()).await);
    let text = format!(
        "tool:exec {}",
        json!({
            "command":"mkfifo gate && cat gate",
            "runInBackground":true,"timeoutMs":-1
        })
    );
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":shell.sid,"branchId":"main","text":text}),
            )
            .await,
    );
    session.idle("main").await.unwrap();
    let task =
        native.rpc("session.exec.pending", target.clone()).await["result"]["tasks"][0]["taskId"]
            .clone();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let (started, command) = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) if task == data.task_id => Some((event.sequence, data)),
            _ => None,
        })
        .unwrap();
    let detached = events
        .iter()
        .find(|event| {
            matches!(&event.kind, EventKind::ToolResult(data)
            if data.request_id == command.request_id
                && data.results.iter().any(|item| item.call_id == command.call_id))
        })
        .unwrap();
    assert!(started < detached.sequence);
    assert!(task.is_string());
    let gate = shell.work.join("gate");
    settled("the command created its FIFO", async {
        while !gate.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut peer = Peer::connect(&shell.server).await;
    peer.initialize().await;
    model.1.store(true, Ordering::SeqCst);
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":shell.sid,"branchId":"main","text":"native"}),
            )
            .await,
    );
    let call = settled("native model call", calls.recv()).await.unwrap();
    let mut reader = Peer::connect(&shell.server).await;
    reader.initialize().await;
    reader
        .ok(
            "session/resume",
            json!({"sessionId":shell.sid,"cwd":shell.work}),
        )
        .await;
    reader
        .updates
        .retain(|u| u["sessionUpdate"] != "session_info_update");
    let [tool, state] = reader.updates.as_slice() else {
        panic!("unexpected updates: {:?}", reader.updates);
    };
    assert_eq!(tool["sessionUpdate"], "tool_call_update");
    assert_eq!(tool["status"], "in_progress");
    assert_eq!(tool["name"], "exec");
    assert_eq!(tool["rawInput"]["runInBackground"], true);
    assert_eq!(state["sessionUpdate"], "state_update");
    assert_eq!(state["state"], "running");
    assert_eq!(state["background"][0]["toolCallId"], tool["toolCallId"]);
    let tool_id = tool["toolCallId"].clone();
    reader.finish().await;
    peer.ok("session/resume", replay.clone()).await;
    assert_eq!(
        history(&peer.updates)
            .iter()
            .filter(|u| u["toolCallId"] == tool_id)
            .filter_map(|u| u["status"].as_str())
            .next_back(),
        Some("in_progress")
    );
    assert!(
        history(&peer.updates)
            .iter()
            .any(|u| u["content"][0]["text"] == "native")
    );
    peer.ok("session/close", id.clone()).await;
    assert_eq!(
        native.rpc("session.exec.pending", target.clone()).await["result"]["tasks"][0]["taskId"],
        task
    );
    call.send(Ok(())).unwrap();
    session.idle("main").await.unwrap();
    peer.ok("session/resume", replay.clone()).await;
    peer.updates.clear();
    peer.ok("session/prompt", prompt(&shell.sid, "mine")).await;
    let mut mine = settled("ACP model call", calls.recv()).await.unwrap();
    peer.ok("session/close", id.clone()).await;
    settled("ACP turn stopped", mine.closed()).await;
    assert!(peer.updates.iter().any(|u| u["stopReason"] == "cancelled"));
    assert_eq!(
        native.rpc("session.exec.pending", target.clone()).await["result"]["tasks"][0]["taskId"],
        task
    );
    assert_ok(&native.rpc("session.detach", id.clone()).await);
    model.1.store(false, Ordering::SeqCst);
    peer.ok("session/resume", replay.clone()).await;
    peer.updates.clear();
    peer.ok("session/close", id.clone()).await;
    assert!(
        peer.updates
            .iter()
            .any(|u| u["toolCallId"] == tool_id && u["status"] == "cancelled")
    );
    assert!(
        peer.updates
            .iter()
            .any(|u| u["state"] == "idle" && u["background"] == json!([]))
    );
    assert_eq!(
        native.rpc("session.exec.pending", target).await["result"]["tasks"],
        json!([])
    );
    peer.updates.clear();
    peer.ok("session/resume", replay).await;
    assert!(
        history(&peer.updates)
            .iter()
            .any(|u| u["content"][0]["text"] == "mine")
    );
    peer.finish().await;
    shell.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_default_change_adopts_and_cancels_a_running_child_without_a_prompt() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    let session = f.session();
    let created = native.rpc("session.branch_create",json!({
        "sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"hold"
    })).await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    let mut call = f.call().await;
    f.peer.updates.clear();
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":child}),
            )
            .await,
    );
    f.peer.wait_update(|u| u["state"] == "running").await;
    assert!(
        !f.peer
            .updates
            .iter()
            .any(|u| u["sessionUpdate"] == "user_message")
    );
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    settled("child model cancelled", call.closed()).await;
    f.peer.wait_update(|u| u["stopReason"] == "cancelled").await;
    session.idle(child).await.unwrap();
    f.finish().await;
}

async fn cross_connection(before: bool) {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let mut native = Client::new_version(&f.server, false, 3).await;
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
    if before {
        let stale = f.send("cross").await;
        f.changed(stale).await;
        f.reload().await;
    }
    let mut other = Peer::connect(&f.server).await;
    other.initialize().await;
    other
        .ok("session/resume", json!({"sessionId":f.id,"cwd":f.store.0}))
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
    let l = if before {
        l
    } else {
        f.changed(l).await;
        f.reload().await;
        f.send("later").await
    };
    let later = f.peer.accepted(l).await;
    f.peer.ended_after_message(&later).await;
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
    let mut native = Client::new_version(&f.server, false, 3).await;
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
        peer.ok("session/prompt", compaction_prompt(id, n, 160))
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
    finish_manual_compaction(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_manual_compaction_before_start() {
    let gate = Arc::new(super::super::branch_context::CompactionGate::default());
    let server = super::super::branch_context::launch_context(Some(gate.clone())).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-");
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    peer.ok("session/prompt", prompt(id, "hello")).await;
    peer.ended(1).await;
    peer.wait_update(|u| u["sessionUpdate"] == "usage_update")
        .await;
    peer.updates.clear();
    gate.hold_resolution.store(true, Ordering::SeqCst);
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    settled("resolving the compaction model", gate.ready.notified()).await;
    peer.notify("session/cancel", json!({"sessionId":id})).await;
    peer.ended(1).await;
    assert_eq!(peer.updates.last().unwrap()["stopReason"], "cancelled");
    let session = server.agent().unwrap().get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let mut relevant = events.iter().filter(|e| {
        matches!(
            e.kind,
            EventKind::ContextCompact(_)
                | EventKind::ContextCompactionStart(_)
                | EventKind::StopInterrupt(_)
                | EventKind::ContextCompaction(_)
        )
    });
    let command = relevant.next().unwrap();
    assert!(matches!(command.kind, EventKind::ContextCompact(_)));
    assert!(matches!(
        relevant.next().unwrap().kind,
        EventKind::StopInterrupt(_)
    ));
    assert!(matches!(&relevant.next().unwrap().kind,
        EventKind::ContextCompaction(end)
        if end.command == Some(command.sequence) && end.start.is_none()
            && matches!(end.outcome, dim_agent_types::ContextCompactionResult::Cancelled { .. })));
    assert!(relevant.next().is_none());
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_manual_compaction_without_a_turn() {
    finish_manual_compaction(false).await;
}

async fn finish_manual_compaction(close: bool) {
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
    if close {
        peer.ok("session/close", json!({"sessionId":id})).await;
    } else {
        peer.notify("session/cancel", json!({"sessionId":id})).await;
        peer.ended(1).await;
        let session = server.agent().unwrap().get_session(id).unwrap();
        assert!(
            branch_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
        );
    }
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
    let mut other = Peer::connect(&f.server).await;
    other.initialize().await;
    other
        .ok("session/resume", json!({"sessionId":f.id,"cwd":f.store.0}))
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
    f.queue_behind_compaction("main").await;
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
    f.peer.compaction_unavailable().await;
    other.compaction_unavailable().await;
    assert!(f.calls.try_recv().is_err());
    other.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn close_after_failed_reattach_preserves_the_other_clients_turn() {
    other_client_after_reconnect(Disconnect::Idle).await;
}

enum Disconnect {
    Idle,
    Stop,
    Submit,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn unconfirmed_cancel_does_not_stop_later_client() {
    other_client_after_reconnect(Disconnect::Submit).await;
}

async fn other_client_after_reconnect(disconnect: Disconnect) {
    let before_attach = matches!(disconnect, Disconnect::Idle);
    let cut_submit = matches!(disconnect, Disconnect::Submit);
    let store = super::super::deletion::Store::new();
    let (tx, mut calls) = mpsc::unbounded_channel();
    let (server, _) = launch_with_model(
        Arc::new(MockTools),
        Arc::new(Model(tx, AtomicBool::new(true))),
        store.config(),
    )
    .await;
    let dir = private_temp_dir("reconnect");
    let endpoint = dir.path().join("fixture.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let path = server.unix_path.clone().unwrap();
    let (allow, mut go) = oneshot::channel();
    let (lost, disconnected) = oneshot::channel();
    let mut lost = Some(lost);
    let (cut_now, mut cut_idle) = oneshot::channel();
    let (attaching, started) = oneshot::channel();
    let mut attaching = Some(attaching);
    let proxy = tokio::spawn(async move {
        let mut methods = Vec::new();
        for round in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            if round == 1 {
                (&mut go).await.unwrap();
            }
            let upstream = UnixStream::connect(&path).await.unwrap();
            let (read, mut write) = upstream.into_split();
            let (requests, mut replies) = socket.into_split();
            let mut requests = BufReader::new(requests).lines();
            let mut responses = BufReader::new(read).lines();
            let mut cut = None;
            loop {
                tokio::select! {
                    _=&mut cut_idle, if round==0 && before_attach=>{
                        lost.take().unwrap().send(()).unwrap();
                        break;
                    }
                    request=requests.next_line()=>{
                        let Ok(Some(line))=request else {break};
                        let frame:Value=serde_json::from_str(&line).unwrap();
                        let name=frame["method"].as_str().unwrap_or_default().to_owned();
                        if round==0 && name==if cut_submit {"session.submit"}else{"session.stop"} {cut=Some(frame["id"].clone());}
                        if attaching.is_some() && before_attach && round==1 && name=="session.attach" {
                            methods.push((round,name));
                            let e=json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32000,"message":"reloading","data":{"appError":"service_reloading"}}});
                            replies.write_all(format!("{e}\n").as_bytes()).await.unwrap();
                            if let Some(tx)=attaching.take() {tx.send(()).unwrap();}
                            continue;
                        }
                        methods.push((round,name));
                        write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
                    }
                    response=responses.next_line()=>{
                        let Ok(Some(line))=response else {break};
                        if let Some(id)=cut.as_ref() {
                            let frame:Value=serde_json::from_str(&line).unwrap();
                            if frame.get("id")==Some(id) {
                                lost.take().unwrap().send(()).unwrap();
                                break;
                            }
                            continue;
                        }
                        if replies.write_all(format!("{line}\n").as_bytes()).await.is_err() {break;}
                    }
                }
            }
        }
        methods
    });
    let client = dim_client::Client::connect_with_features(
        &dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: "unused".into(),
                embedded: false,
            },
            profile: None,
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
        &[
            dim_agent_types::USAGE_SOURCE_FEATURE,
            dim_agent_types::TOOL_LIVE_FEATURE,
        ],
    )
    .await
    .unwrap();
    let mut peer = Peer::mount(client, None).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
    let id = opened["sessionId"].as_str().unwrap();
    let mut other = Client::new_version(&server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":id})).await);
    let mut unanswered = None;
    if cut_submit {
        unanswered = Some(
            peer.send(
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"mine"}]}),
            )
            .await,
        );
        let first = settled("first model", calls.recv()).await.unwrap();
        settled("cut before submit reply", disconnected)
            .await
            .unwrap();
        peer.notify("session/cancel", json!({"sessionId":id})).await;
        let fence = peer.send("session/list", json!({})).await;
        let answer = peer.reply(fence).await;
        assert_eq!(answer["error"]["code"], -32001);
        first.send(Ok(())).unwrap();
    } else if before_attach {
        cut_now.send(()).unwrap();
        settled("disconnect idle session", disconnected)
            .await
            .unwrap();
    } else {
        peer.ok("session/prompt", prompt(id, "mine")).await;
        let mut first = settled("first model", calls.recv()).await.unwrap();
        peer.wait_update(|u| u["state"] == "running").await;
        peer.notify("session/cancel", json!({"sessionId":id})).await;
        settled("cut after stop", disconnected).await.unwrap();
        settled("old cancelled", first.closed()).await;
    }
    let session = server.agent().unwrap().get_session(id).unwrap();
    session.idle("main").await.unwrap();
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"other client"}),
            )
            .await,
    );
    let second = settled("second model", calls.recv()).await.unwrap();
    allow.send(()).unwrap();
    if before_attach {
        settled("attempted to reattach", started).await.unwrap();
        let closed = peer.send("session/close", json!({"sessionId":id})).await;
        assert_eq!(peer.reply(closed).await["result"], json!({}));
    }
    if let Some(id) = unanswered {
        let res = peer.reply(id).await;
        assert!(res["result"]["messageId"].is_string());
        peer.ok("session/list", json!({})).await;
    } else if !before_attach {
        peer.ended(1).await;
        while peer.updates.last().unwrap()["state"] != "running" {
            let frame = peer.read().await;
            peer.update(frame);
        }
        peer.ok("session/list", json!({})).await;
    }
    second.send(Ok(())).expect("other client still running");
    session.idle("main").await.unwrap();
    drop((other, session));
    if !before_attach {
        peer.ended(2).await;
    }
    let reasons: Vec<_> = peer
        .updates
        .iter()
        .filter_map(|u| u["stopReason"].as_str().map(str::to_owned))
        .collect();
    peer.finish().await;
    let methods = settled("proxy stopped", proxy).await.unwrap();
    assert!(
        !methods
            .iter()
            .any(|(round, name)| *round == 1 && name == "session.turn.get")
    );
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        !methods
            .iter()
            .any(|(round, name)| *round == 1 && name == "session.stop"),
        "other client's model was cancelled, reasons={reasons:?}, calls={methods:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn disconnected_stop_preserves_the_other_clients_turn() {
    other_client_after_reconnect(Disconnect::Stop).await;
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
        let mut native = Client::new_version(&f.server, false, 3).await;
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
        other.wait_update(|u| u["state"] == "running").await;
        let shared = other.send("session/prompt", prompt(&f.id, "shared")).await;
        let inputs = f.inputs("main", 2).await;
        let mid = other.accepted(shared).await;
        assert_eq!(inputs[1], mid);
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
        assert_eq!(
            f.peer
                .updates
                .iter()
                .filter(|u| u["messageId"] == mid)
                .count(),
            1
        );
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
        drop(native);
        f.finish().await;
    }
}

async fn leave_running_branch(
    f: &mut Fixture,
    other: &mut Peer,
    native: &mut Client,
    branch: &str,
) {
    for peer in [&mut f.peer, &mut *other] {
        peer.wait_update(|u| u["state"] == "running").await;
    }
    let params = json!({"sessionId":f.id,"branchId":branch});
    assert_ok(&native.rpc("session.branch_set_default", params).await);
    for peer in [&mut f.peer, other] {
        peer.ended(1).await;
        assert_eq!(peer.updates.last().unwrap()["stopReason"], "error");
        peer.updates.clear();
    }
}

async fn return_to_running_branch(
    f: &mut Fixture,
    other: &mut Peer,
    native: &mut Client,
    branch: &str,
) {
    for peer in [&mut f.peer, &mut *other] {
        peer.ended(1).await;
        peer.updates.clear();
    }
    let params = json!({"sessionId":f.id,"branchId":branch});
    assert_ok(&native.rpc("session.branch_set_default", params).await);
    for peer in [&mut f.peer, other] {
        peer.wait_update(|u| u["state"] == "running").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_retry_does_not_stop_a_later_release_after_a_switch() {
    for redirect in [false, true] {
        let mut f = Fixture::start().await;
        let session = f.session();
        let mut native = Client::new_version(&f.server, false, 3).await;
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
        let shared = other.ok("session/prompt", prompt(&f.id, "shared")).await;
        let model = f.call().await;
        if let Some(branch) = &child {
            leave_running_branch(&mut f, &mut other, &mut native, branch).await;
        } else {
            f.peer.wait_update(|u| u["state"] == "running").await;
        }
        release.send(()).unwrap();
        assert_eq!(f.peer.accepted(pending).await, shared["messageId"]);
        if let Some(branch) = child {
            let rejected = f.send("next").await;
            f.changed(rejected).await;
            f.reload().await;
            f.peer.ok("session/prompt", prompt(&f.id, "next")).await;
            f.call().await.send(Ok(())).expect("new branch stopped");
            session.idle(&branch).await.unwrap();
            other.ended(1).await;
            assert_eq!(other.updates.last().unwrap()["stopReason"], "end_turn");
            return_to_running_branch(&mut f, &mut other, &mut native, "main").await;
        }
        f.peer.ok("session/list", json!({})).await;
        model.send(Ok(())).expect("late release stopped");
        f.peer.ended(1).await;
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
        let mut native = Client::new_version(&f.server, false, 3).await;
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
        let (mut other, pending, release) = pause_shared_prompt(&mut f).await;
        f.cancel_idle().await;
        f.peer.ok("session/list", json!({})).await;
        assert_ok(
            &native
                .rpc("session.branch_set_default", target(&child))
                .await,
        );
        other.wait_update(|u| u["sessionUpdate"] == "notice").await;
        other.ok("session/resume", f.replay_request()).await;
        other.updates.clear();
        let shared = other.ok("session/prompt", prompt(&f.id, "shared")).await;
        let work = f.call().await;
        leave_running_branch(&mut f, &mut other, &mut native, "main").await;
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
        other.wait_update(|u| u["state"] == "running").await;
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
        return_to_running_branch(&mut f, &mut other, &mut native, &child).await;
        work.send(Ok(()))
            .expect("child stopped by cancellation on main");
        f.peer.ended(1).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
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
    let mut native = Client::new_version(&f.server, false, 3).await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_calls_keep_their_name_input_and_result_on_replay() {
    let store = super::super::deletion::Store::new();
    let mut config = store.config();
    config.session_defaults.tools = Some(vec!["echo".into()]);
    config.session_defaults.permission_policy.allowed_tools = vec!["echo".into()];
    let (server, _) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
    let id = opened["sessionId"].as_str().unwrap();
    let mut request = prompt(id, "tool");
    request["prompt"][0]["text"] = json!(r#"tool:echo {"text":"hello"}"#);
    peer.ok("session/prompt", request).await;
    peer.ended(1).await;
    let tools = |updates: &[Value]| {
        updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "tool_call_update")
            .cloned()
            .collect::<Vec<_>>()
    };
    let live = tools(&peer.updates);
    let first = live.first().unwrap();
    assert_eq!(first["name"], "echo");
    assert_eq!(first["title"], "echo");
    assert!(live.iter().all(|u| u["toolCallId"] == first["toolCallId"]));
    assert!(
        live.iter()
            .any(|u| u["rawInput"] == json!({"text":"hello"}))
    );
    let last = live.last().unwrap();
    assert_eq!(last["status"], "completed");
    assert_eq!(last["content"][0]["content"]["text"], "hello");
    peer.updates.clear();
    let replay = json!({"sessionId":id,"cwd":store.0,"replayFrom":{"type":"start"}});
    peer.ok("session/resume", replay).await;
    let mut merged = first.clone();
    for patch in &live[1..] {
        merged
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
    }
    assert_eq!(tools(history(&peer.updates)), [merged]);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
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
        peer.ok("session/resume", json!({"sessionId":id,"cwd":cwd}))
            .await;
        assert_eq!(peer.states(), ["idle"]);
        peer.updates.clear();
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
    peer.wait_update(|u| u["state"] == "requires_action").await;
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

    async fn observe(&self, observer: &mut Peer) -> Value {
        observer.initialize().await;
        observer
            .ok(
                "session/resume",
                json!({"sessionId":self.id,"cwd":self.store.0}),
            )
            .await;
        let first = &self.requests[0]["params"]["subject"]["toolCall"]["toolCallId"];
        let mut first_id = None;
        for _ in 0..2 {
            loop {
                let frame = observer.read().await;
                if frame["method"] == "session/request_permission" {
                    if &frame["params"]["subject"]["toolCall"]["toolCallId"] == first {
                        first_id = Some(frame["id"].clone());
                    }
                    break;
                }
                observer.update(frame);
            }
        }
        observer
            .wait_update(|update| update["state"] == "requires_action")
            .await;
        first_id.expect("first tool requires approval on the observer")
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

async fn expect_permission_resumed(peer: &mut Peer, request_id: &Value) {
    let first = peer.read().await;
    let second = peer.read().await;
    let (withdrawn, running) = if first["method"] == "$/cancel_request" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(withdrawn["method"], "$/cancel_request", "{withdrawn}");
    assert_eq!(withdrawn["params"]["requestId"], *request_id);
    assert_eq!(running["params"]["update"]["sessionUpdate"], "state_update");
    assert_eq!(running["params"]["update"]["state"], "running");
    peer.update(running);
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
        } else if allow {
            pair.respond(0, "allow").await;
            expect_permission_resumed(&mut pair.peer, &pair.requests[0]["id"]).await;
        } else {
            pair.respond(0, "deny").await;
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
    let first_id = pair.observe(&mut observer).await;
    pair.respond(0, "allow").await;
    settled("tool executing", pair.gate.started.notified()).await;
    expect_permission_resumed(&mut observer, &first_id).await;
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
    let mut observer = Peer::connect_to(endpoint, None).await;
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

#[tokio::test]
async fn compaction_update_matches_live_and_replay_on_real_server() {
    let gate = Arc::new(super::super::branch_context::CompactionGate::default());
    let server = super::super::branch_context::launch_context(Some(gate.clone())).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-replay-");
    let cwd = home.path().canonicalize().unwrap();
    let opened = peer.ok("session/new", json!({"cwd":cwd})).await;
    let id = opened["sessionId"].as_str().unwrap();
    for n in 1..=3 {
        peer.ok("session/prompt", compaction_prompt(id, n, 160))
            .await;
        peer.ended(n).await;
    }
    peer.updates.clear();
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    settled("compaction started", gate.ready.notified()).await;
    peer.wait_update(|u| u["sessionUpdate"] == "compaction_update" && u["status"] == "in_progress")
        .await;
    gate.proceed.notify_one();
    tokio::time::timeout(Duration::from_secs(3), peer.ended(1))
        .await
        .unwrap();
    let live: Vec<_> = peer
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "compaction_update")
        .cloned()
        .collect();
    assert_eq!(live.len(), 2, "{live:?}");
    assert_eq!(live[0]["status"], "in_progress");
    assert_eq!(live[1]["status"], "completed");
    assert_eq!(live[0]["compactionId"], live[1]["compactionId"]);
    assert!(live[1].get("error").is_none(), "{live:?}");
    let end_pos = peer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "compaction_update" && u["status"] == "completed")
        .unwrap();
    let idle_pos = peer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
        .unwrap();
    assert!(end_pos < idle_pos, "{:?}", peer.updates);

    let mut observer = Peer::connect(&server).await;
    observer.initialize().await;
    observer
        .ok(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"replayFrom":{"type":"start"}}),
        )
        .await;
    let replay_pos = observer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let replayed: Vec<_> = observer.updates[..replay_pos]
        .iter()
        .filter(|u| u["sessionUpdate"] == "compaction_update")
        .cloned()
        .collect();
    assert_eq!(replayed, live, "replayed={replayed:?} live={live:?}");
    observer
        .wait_update(|u| u["sessionUpdate"] == "usage_update")
        .await;
    observer.finish().await;
    peer.ok("session/close", json!({"sessionId": id})).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn fork_copies_history_accepts_prompt_and_replays_on_real_server() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    f.peer
        .ok("session/prompt", prompt(&f.id, "before fork"))
        .await;
    f.peer.ended(1).await;

    let cwd = f.store.0.canonicalize().unwrap();
    let forked = f
        .peer
        .ok("session/fork", json!({"sessionId":f.id,"cwd":cwd}))
        .await;
    let fork_id = forked["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(fork_id, f.id);

    f.peer
        .ok("session/prompt", prompt(&fork_id, "after fork"))
        .await;
    f.peer.ended(2).await;

    let mut observer = Peer::connect(&f.server).await;
    observer.initialize().await;
    observer
        .ok(
            "session/resume",
            json!({"sessionId":fork_id,"cwd":cwd,"replayFrom":{"type":"start"}}),
        )
        .await;
    let replay_pos = observer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let user_texts: Vec<_> = observer.updates[..replay_pos]
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message")
        .filter_map(|u| u["content"][0]["text"].as_str())
        .collect();
    assert_eq!(user_texts, ["before fork", "after fork"]);
    observer.finish().await;
    f.finish().await;
}

#[tokio::test]
async fn fork_immediately_resumes_with_replay_on_same_connection() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    f.peer
        .ok("session/prompt", prompt(&f.id, "before fork"))
        .await;
    f.peer.ended(1).await;

    let cwd = f.store.0.canonicalize().unwrap();
    let forked = f
        .peer
        .ok("session/fork", json!({"sessionId": f.id, "cwd": cwd}))
        .await;
    let fork_id = forked["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(fork_id, f.id);

    f.peer.updates.clear();
    f.peer
        .ok(
            "session/resume",
            json!({"sessionId": fork_id, "cwd": cwd, "replayFrom": {"type": "start"}}),
        )
        .await;
    let replay_pos = f
        .peer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let user_texts: Vec<_> = f.peer.updates[..replay_pos]
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message")
        .filter_map(|u| u["content"][0]["text"].as_str())
        .collect();
    assert_eq!(user_texts, ["before fork"]);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returning_to_compacting_branch_does_not_reopen_cancelled_compaction_on_real_server() {
    let gate = Arc::new(super::super::branch_context::CompactionGate::default());
    let server = super::super::branch_context::launch_context(Some(gate.clone())).await;
    let home = temp_dir("acp-compact-return-");
    let cwd = home.path().canonicalize().unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    let opened = native
        .rpc(
            "session.create",
            json!({
                "cwd":cwd,
                "tools":["branch"],
                "permissionPolicy":{"allowedTools":["branch"]},
                "model":{"provider":"mock","modelId":"initial"}
            }),
        )
        .await;
    assert_ok(&opened);
    let id = opened["result"]["sessionId"].as_str().unwrap();
    let main = json!({"sessionId":id,"branchId":"main"});
    for n in 1..=3 {
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":format!("{}-{n}","hello ".repeat(160))}),
                )
                .await,
        );
        assert_ok(&native.rpc("session.idle", main.clone()).await);
    }
    let at = native.rpc("session.turn.get", main.clone()).await;
    let branch = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at["result"]["through"],"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = json!({"sessionId":id,"branchId":branch["result"]["branch"]["branchId"]});
    assert_ok(&native.rpc("session.idle", child.clone()).await);
    assert_ok(&native.rpc("session.idle", main.clone()).await);

    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("session/resume", json!({"sessionId":id,"cwd":cwd}))
        .await;
    peer.updates.clear();

    let mut owner = Client::new_version(&server, false, 3).await;
    let compact = owner.send("session.context.compact", main.clone()).await;
    settled("compaction started", gate.ready.notified()).await;
    peer.wait_update(|u| u["state"] == "running").await;
    assert_ok(&native.rpc("session.branch_set_default", child).await);
    peer.wait_update(|u| u["state"] == "idle").await;
    let first = std::mem::take(&mut peer.updates);

    assert_ok(&native.rpc("session.branch_set_default", main).await);
    peer.wait_update(|u| u["state"] == "running").await;
    gate.proceed.notify_one();
    assert_eq!(
        owner.response(compact).await["result"]["status"],
        "completed"
    );
    peer.wait_update(|u| u["state"] == "idle").await;
    peer.wait_update(|u| u["sessionUpdate"] == "usage_update")
        .await;
    let later = std::mem::take(&mut peer.updates);

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();

    let first_statuses: Vec<_> = first
        .iter()
        .filter(|u| u["sessionUpdate"] == "compaction_update")
        .map(|u| (u["compactionId"].as_str(), u["status"].as_str()))
        .collect();
    assert_eq!(first_statuses.len(), 2, "{first_statuses:?}");
    assert_eq!(first_statuses[0].1, Some("in_progress"));
    assert_eq!(first_statuses[1].1, Some("cancelled"));
    assert_eq!(first_statuses[0].0, first_statuses[1].0);
    let later_compactions: Vec<_> = later
        .iter()
        .filter(|u| u["sessionUpdate"] == "compaction_update")
        .collect();
    assert!(
        later_compactions.is_empty(),
        "unexpected compaction_update after return: {later_compactions:?}"
    );
}

async fn goal_fixture() -> (Fixture, Client) {
    let store = super::super::deletion::Store::new();
    let home = store.0.join("home");
    let (tx, calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(true)));
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(model.clone()),
        ServerConfig {
            product_home: Some(home),
            ..store.config()
        },
        dim_app_server::collaboration::install,
        |builder| {
            dim_goal::install(builder);
            builder
                .require_part(dim_goal::SESSION_PART)
                .require_part(dim_goal::BRANCH_PART);
        },
    )
    .await
    .unwrap();

    let mut native = Client::new_version(&server, false, 3).await;
    let p = reasoning_provider(&mut native, BASE).await;
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({"providerId": p, "modelId": "alpha"}),
            )
            .await,
    );

    let mut peer = Peer::connect(&server).await;
    let init = peer
        .ok(
            "initialize",
            json!({
                "protocolVersion": 2,
                "info": {"name": "test", "version": "1"},
                "capabilities": {"_meta": {"ai.lody/goal": {"version": 1}}}
            }),
        )
        .await;
    assert_eq!(
        init["capabilities"]["_meta"]["ai.lody/goal"],
        json!({
            "version": 1,
            "actions": ["set", "pause", "resume", "clear"],
            "controlActions": ["pause", "clear"],
            "promptActions": ["set", "pause", "resume", "clear"],
        })
    );
    let opened = peer.ok("session/new", json!({"cwd": store.0})).await;
    let id = opened["sessionId"].as_str().unwrap().to_owned();

    (
        Fixture {
            store,
            model,
            calls,
            server,
            peer,
            id,
        },
        native,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_goal_controls_work_end_to_end_on_real_server() {
    let (
        Fixture {
            mut peer,
            id,
            mut calls,
            server,
            store: _store,
            ..
        },
        _native,
    ) = goal_fixture().await;
    let set_params = json!({
        "sessionId": id,
        "idempotencyKey": "goal-set-1",
        "prompt": [
            {"type": "text", "text": "FALLBACK_ONLY"},
            {"type": "image", "mimeType": "image/png", "data": "invalid"}
        ],
        "_meta": {"ai.lody/goal_control": {"version": 1, "action": "set", "objective": "Reach orbit"}}
    });
    let first = peer.ok("session/prompt", set_params.clone()).await;
    let dup = peer.ok("session/prompt", set_params).await;
    assert_eq!(first["messageId"], dup["messageId"]);

    let first_call = settled("goal set turn started", calls.recv())
        .await
        .unwrap();
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u["_meta"]["ai.lody/goal"]["objective"] == "Reach orbit"
            && u["_meta"]["ai.lody/goal"]["status"] == "active"
    })
    .await;

    let paused = peer
        .ok(
            "_lody/session/goal",
            json!({"sessionId": id, "action": "pause"}),
        )
        .await;
    assert_eq!(paused["goal"]["status"], "paused");
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u["_meta"]["ai.lody/goal"]["status"] == "paused"
    })
    .await;
    assert!(
        !peer.updates.iter().any(
            |u| u["sessionUpdate"] == "user_message" && u.to_string().contains("FALLBACK_ONLY")
        ),
        "placeholder leaked as user_message: {:?}",
        peer.updates
    );
    peer.updates.clear();
    let _ = first_call.send(Ok(()));
    peer.wait_update(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
        .await;
    peer.updates.clear();

    let resumed = peer
        .ok(
            "session/prompt",
            json!({
                "sessionId": id,
                "prompt": [],
                "_meta": {"lody": {"goalControl": {"version": 1, "action": "resume"}}}
            }),
        )
        .await;
    assert!(resumed["messageId"].is_string(), "{resumed}");
    let resume_call = settled("goal resume turn started", calls.recv())
        .await
        .unwrap();
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u["_meta"]["ai.lody/goal"]["status"] == "active"
    })
    .await;
    peer.updates.clear();
    let cleared = peer
        .ok(
            "_lody/session/goal",
            json!({"sessionId": id, "action": "clear"}),
        )
        .await;
    assert_eq!(cleared["goal"], Value::Null);
    peer.wait_update(|u| {
        u["sessionUpdate"] == "session_info_update"
            && u["_meta"].get("ai.lody/goal") == Some(&Value::Null)
    })
    .await;
    peer.updates.clear();
    let _ = resume_call.send(Ok(()));
    peer.wait_update(|u| u["sessionUpdate"] == "state_update" && u["state"] == "idle")
        .await;

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_fork_at_turn_uses_live_and_replayed_turn_ids_on_real_server() {
    let store = super::super::deletion::Store::new();
    let cwd = store.0.canonicalize().unwrap();
    let (tx, mut calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(true)));
    let (server, _) = launch_with_model(Arc::new(MockTools), model, store.config()).await;

    let caps = json!({"_meta": {"ai.lody/fork_at_turn": {"version": 1}}});
    let mut peer = Peer::connect(&server).await;
    let init = peer
        .ok(
            "initialize",
            json!({"protocolVersion": 2, "info": {"name": "test", "version": "1"}, "capabilities": caps}),
        )
        .await;
    assert_eq!(
        init["capabilities"]["_meta"]["ai.lody/fork_at_turn"],
        json!({"version": 1})
    );
    let opened = peer.ok("session/new", json!({"cwd": cwd})).await;
    let id = opened["sessionId"].as_str().unwrap().to_owned();

    async fn run_turn(
        peer: &mut Peer,
        calls: &mut mpsc::UnboundedReceiver<Reply>,
        id: &str,
        text: &str,
    ) -> String {
        peer.updates.clear();
        peer.ok(
            "session/prompt",
            json!({"sessionId": id, "prompt": [{"type": "text", "text": text}]}),
        )
        .await;
        let call = settled(text, calls.recv()).await.unwrap();
        let _ = call.send(Ok(()));
        peer.wait_update(|u| u["sessionUpdate"] == "state_update" && u["stopReason"] == "end_turn")
            .await;
        let agent = peer
            .updates
            .iter()
            .find(|u| u["sessionUpdate"] == "agent_message_chunk")
            .expect("agent_message_chunk");
        let turn_id = agent["_meta"]["ai.lody/turn_id"]
            .as_str()
            .expect("ai.lody/turn_id")
            .to_owned();
        assert_eq!(agent["_meta"]["lody"]["turnId"], turn_id);
        assert!(
            peer.updates.iter().any(|u| {
                u["sessionUpdate"] == "user_message"
                    && u["_meta"]["ai.lody/turn_id"] == turn_id
                    && u["_meta"]["lody"]["turnId"] == turn_id
            }),
            "user_message missing turn_id {turn_id}: {:?}",
            peer.updates
        );
        turn_id
    }

    let t1 = run_turn(&mut peer, &mut calls, &id, "first turn").await;
    let t2 = run_turn(&mut peer, &mut calls, &id, "second turn").await;
    assert_ne!(t1, t2);

    peer.updates.clear();
    peer.ok(
        "session/prompt",
        json!({"sessionId": id, "prompt": [{"type": "text", "text": "third open turn"}]}),
    )
    .await;
    let open_call = settled("third turn open", calls.recv()).await.unwrap();
    peer.wait_update(|u| {
        u["sessionUpdate"] == "user_message"
            && u["_meta"]["ai.lody/turn_id"]
                .as_str()
                .is_some_and(|t| t != t1 && t != t2)
    })
    .await;
    let t3 = peer
        .updates
        .iter()
        .find_map(|u| {
            (u["sessionUpdate"] == "user_message")
                .then(|| u["_meta"]["ai.lody/turn_id"].as_str())
                .flatten()
                .map(str::to_owned)
        })
        .unwrap();

    peer.error(
        "session/fork",
        json!({
            "sessionId": id,
            "cwd": cwd,
            "_meta": {"ai.lody/fork_at_turn": {"version": 1, "turnId": t3}}
        }),
        -32602,
    )
    .await;
    peer.error(
        "session/fork",
        json!({
            "sessionId": id,
            "cwd": cwd,
            "_meta": {"ai.lody/fork_at_turn": {"version": 1, "turnId": "missing-turn"}}
        }),
        -32602,
    )
    .await;

    peer.updates.clear();
    let _ = open_call.send(Ok(()));
    peer.wait_update(|u| u["sessionUpdate"] == "state_update" && u["stopReason"] == "end_turn")
        .await;

    let fork1 = peer
        .ok(
            "session/fork",
            json!({
                "sessionId": id,
                "cwd": cwd,
                "_meta": {"ai.lody/fork_at_turn": {"version": 1, "turnId": t1}}
            }),
        )
        .await;
    let fork1_id = fork1["sessionId"].as_str().unwrap().to_owned();

    let mut observer = Peer::connect(&server).await;
    observer
        .ok(
            "initialize",
            json!({"protocolVersion": 2, "info": {"name": "obs", "version": "1"}, "capabilities": caps}),
        )
        .await;
    observer
        .ok(
            "session/resume",
            json!({"sessionId": fork1_id, "cwd": cwd, "replayFrom": {"type": "start"}}),
        )
        .await;
    let end1 = observer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let fork1_texts: Vec<_> = observer.updates[..end1]
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message")
        .filter_map(|u| u["content"][0]["text"].as_str())
        .collect();
    assert_eq!(fork1_texts, ["first turn"]);

    observer.updates.clear();
    observer
        .ok(
            "session/resume",
            json!({"sessionId": id, "cwd": cwd, "replayFrom": {"type": "start"}}),
        )
        .await;
    let end_src = observer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let replayed_turns: Vec<_> = observer.updates[..end_src]
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message")
        .map(|u| {
            let top = u["_meta"]["ai.lody/turn_id"].as_str().unwrap().to_owned();
            assert_eq!(u["_meta"]["lody"]["turnId"], top);
            top
        })
        .collect();
    assert_eq!(replayed_turns, [t1.clone(), t2.clone(), t3.clone()]);

    let fork2 = observer
        .ok(
            "session/fork",
            json!({
                "sessionId": id,
                "cwd": cwd,
                "_meta": {"lody": {"forkAtTurn": {"version": 1, "turnId": replayed_turns[1]}}}
            }),
        )
        .await;
    let fork2_id = fork2["sessionId"].as_str().unwrap().to_owned();
    observer.updates.clear();
    observer
        .ok(
            "session/resume",
            json!({"sessionId": fork2_id, "cwd": cwd, "replayFrom": {"type": "start"}}),
        )
        .await;
    let end2 = observer
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    let fork2_texts: Vec<_> = observer.updates[..end2]
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message")
        .filter_map(|u| u["content"][0]["text"].as_str())
        .collect();
    assert_eq!(fork2_texts, ["first turn", "second turn"]);
    observer.finish().await;

    let mut plain = Peer::connect(&server).await;
    let plain_init = plain.initialize().await;
    assert!(plain_init["capabilities"].get("_meta").is_none());
    plain
        .ok(
            "session/resume",
            json!({"sessionId": id, "cwd": cwd, "replayFrom": {"type": "start"}}),
        )
        .await;
    let end_plain = plain
        .updates
        .iter()
        .position(|u| u["sessionUpdate"] == "replay_complete")
        .unwrap();
    for u in &plain.updates[..end_plain] {
        assert!(
            u.get("_meta").is_none(),
            "undeclared client received turn_id metadata: {u}"
        );
    }
    plain.finish().await;

    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_unconsumed_append_gets_turn_id_only_when_consumed_on_real_server() {
    let store = super::super::deletion::Store::new();
    let cwd = store.0.canonicalize().unwrap();
    let (tx, mut calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(true)));
    let (server, _) = launch_with_model(Arc::new(MockTools), model, store.config()).await;
    let mut peer = Peer::connect(&server).await;
    peer.ok(
        "initialize",
        json!({
            "protocolVersion": 2,
            "info": {"name": "test", "version": "1"},
            "capabilities": {"_meta": {"ai.lody/fork_at_turn": {"version": 1}}}
        }),
    )
    .await;
    let opened = peer.ok("session/new", json!({"cwd": cwd})).await;
    let id = opened["sessionId"].as_str().unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    assert_ok(&native.rpc("session.attach", json!({"sessionId": id})).await);

    peer.ok("session/prompt", prompt(id, "first")).await;
    let first = settled("first model call", calls.recv()).await.unwrap();
    let added = native
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "mode": "append", "text": "note"}),
        )
        .await;
    assert_ok(&added);
    let note = added["result"]["event"]["id"].as_str().unwrap();
    peer.wait_update(|u| u["messageId"] == note).await;
    first.send(Ok(())).unwrap();
    peer.ended(1).await;

    let session = server.agent().unwrap().get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == note))
    );
    let note_after_first: Vec<_> = peer
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == note)
        .collect();
    assert_eq!(note_after_first.len(), 1, "{note_after_first:?}");
    assert!(
        note_after_first[0].get("_meta").is_none(),
        "unconsumed append must not carry turn_id: {:?}",
        note_after_first[0]
    );

    peer.updates.clear();
    peer.ok("session/prompt", prompt(id, "second")).await;
    let second = settled("second model call", calls.recv()).await.unwrap();
    second.send(Ok(())).unwrap();
    peer.ended(1).await;

    let second_turn = peer
        .updates
        .iter()
        .find(|u| u["sessionUpdate"] == "agent_message_chunk")
        .unwrap()["_meta"]["ai.lody/turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let patch = peer
        .updates
        .iter()
        .find(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == note)
        .expect("consumed append gets turn_id patch");
    assert!(patch.get("content").is_none(), "{patch}");
    assert_eq!(
        patch["_meta"],
        json!({"ai.lody/turn_id": second_turn, "lody": {"turnId": second_turn}})
    );

    peer.ok("session/list", json!({})).await;
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ownership_queued_goal_clear_stays_on_the_viewed_branch() {
    let (mut f, mut native) = goal_fixture().await;
    let session = f.session();
    let id = f.id.clone();
    let target = |branch: &str| json!({"sessionId":id,"branchId":branch});
    f.model.1.store(false, Ordering::SeqCst);
    let branch = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main",
        "at":session.sequence("main").unwrap(),"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    for branch in ["main", child] {
        let mut args = target(branch);
        args["objective"] = json!(format!("Keep {branch}"));
        if branch == "main" {
            f.peer
                .ok("session/prompt", prompt(&id, "/goal set Keep main"))
                .await;
        } else {
            assert_ok(&native.rpc("session.goal.set", args).await);
        }
        let call = f.call().await;
        assert_ok(&native.rpc("session.goal.pause", target(branch)).await);
        let _ = call.send(Ok(()));
        session.idle(branch).await.unwrap();
    }
    f.peer.wait_update(|u| u["stopReason"] == "end_turn").await;
    f.peer.updates.clear();
    let (ready, release) = dim_acp::lookup_gate::install(format!("slash-result:{id}"));
    f.peer.ok("session/prompt", prompt(&id, "/goal")).await;
    settled("first goal command", ready).await.unwrap();
    f.peer.updates.clear();
    let clear = prompt(&id, "/goal clear");
    let queued = f.peer.ok("session/prompt", clear.clone()).await;
    let (switched, finish) = dim_acp::lookup_gate::install(format!("switched:{id}"));
    assert_ok(
        &native
            .rpc("session.branch_set_default", target(child))
            .await,
    );
    settled("child selected", switched).await.unwrap();
    finish.send(()).unwrap();
    release.send(()).unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.peer.ok("session/prompt", clear).await, queued);
    let reason: Vec<_> = f
        .peer
        .updates
        .iter()
        .filter_map(|u| u["stopReason"].as_str())
        .collect();
    assert_eq!(reason, ["cancelled"]);
    let control = json!({"sessionId":id,"prompt":[],
        "_meta":{"ai.lody/goal_control":{"version":1,"action":"clear"}}});
    for (method, args) in [
        ("session/prompt", control),
        (
            "_lody/session/goal",
            json!({"sessionId":id,"action":"clear"}),
        ),
    ] {
        assert_eq!(
            f.peer.error(method, args, -32001).await,
            json!({"code":"conversation_changed","sessionId":id})
        );
    }
    for branch in ["main", child] {
        let current = native.rpc("session.goal.get", target(branch)).await;
        assert_eq!(
            current["result"]["goal"]["objective"],
            format!("Keep {branch}"),
            "{current}"
        );
    }
    f.peer.ok("session/resume", f.replay_request()).await;
    f.peer.updates.clear();
    let mut fresh = prompt(&id, "/goal clear");
    fresh["idempotencyKey"] = json!("fresh");
    f.peer.ok("session/prompt", fresh).await;
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    f.peer
        .wait_update(|u| {
            u["sessionUpdate"] == "session_info_update"
                && u["_meta"].get("ai.lody/goal") == Some(&Value::Null)
        })
        .await;
    let current = native.rpc("session.goal.get", target(child)).await;
    assert_ok(&current);
    assert!(current["result"]["goal"].is_null());
    f.finish().await;
}
