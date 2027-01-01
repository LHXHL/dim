use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio::net::UnixListener;

struct Relay {
    _dir: tempfile::TempDir,
    listener: Arc<UnixListener>,
    forward: tokio::task::JoinHandle<()>,
    calls: mpsc::UnboundedReceiver<(Value, oneshot::Sender<()>)>,
}

impl Relay {
    async fn connect(f: &mut Fixture) -> Self {
        Self::start(f, false).await
    }

    async fn start(f: &mut Fixture, pause_after_start: bool) -> Self {
        let (mut peer, relay) = Self::open(&f.server, pause_after_start).await;
        std::mem::swap(&mut f.peer, &mut peer);
        peer.finish().await;
        f.attach().await;
        f.peer.updates.clear();
        relay
    }

    async fn open(server: &RunningServer, pause_after_start: bool) -> (Peer, Self) {
        let (mut peer, relay) = Self::uninitialized(server, pause_after_start).await;
        peer.initialize().await;
        (peer, relay)
    }

    async fn uninitialized(server: &RunningServer, pause_after_start: bool) -> (Peer, Self) {
        let dir = private_temp_dir("acp-stop-");
        let endpoint = dir.path().join("relay");
        let listener = Arc::new(UnixListener::bind(&endpoint).unwrap());
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let relay = Self::listen(server, dir, listener, pause_after_start);
        (Peer::connect_to(endpoint, None).await, relay)
    }

    fn listen(
        server: &RunningServer,
        dir: tempfile::TempDir,
        listener: Arc<UnixListener>,
        pause_after_start: bool,
    ) -> Self {
        let (send, calls) = mpsc::unbounded_channel();
        let server = server.unix_path.clone().unwrap();
        let accept = listener.clone();
        let forward = tokio::spawn(async move {
            let (mut client, _) = accept.accept().await.unwrap();
            let mut native = UnixStream::connect(server).await.unwrap();
            let (read, mut replies) = client.split();
            let (mut responses, mut write) = native.split();
            let requests = async {
                let mut lines = BufReader::new(read).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if matches!(
                        frame["method"].as_str(),
                        Some(
                            "session.input.withdraw"
                                | "session.stop"
                                | "session.context.compact"
                                | "attachment.read"
                        )
                    ) {
                        let (resume, wait) = oneshot::channel();
                        send.send((frame, resume)).unwrap();
                        wait.await.unwrap();
                    }
                    write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .unwrap();
                }
            };
            let notifications = async {
                if pause_after_start {
                    let mut lines = BufReader::new(responses).lines();
                    while let Some(line) = lines.next_line().await.unwrap() {
                        let frame: Value = serde_json::from_str(&line).unwrap();
                        replies
                            .write_all(format!("{line}\n").as_bytes())
                            .await
                            .unwrap();
                        let event = &frame["params"]["event"];
                        if event["type"] == "turn" && event["name"] == "start" {
                            std::future::pending::<()>().await;
                        }
                    }
                } else {
                    let _ = tokio::io::copy(&mut responses, &mut replies).await;
                }
            };
            tokio::select! {
                _ = requests => {},
                _ = notifications => {},
            }
        });
        Self {
            _dir: dir,
            listener,
            forward,
            calls,
        }
    }

    async fn next(&mut self, method: &str) -> (Value, oneshot::Sender<()>) {
        let (frame, resume) = tokio::time::timeout(Duration::from_secs(10), self.calls.recv())
            .await
            .unwrap_or_else(|_| panic!("missing {method}"))
            .unwrap();
        assert_eq!(frame["method"], method);
        (frame["params"].clone(), resume)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delayed_withdrawal_still_targets_the_original_turn() {
    let mut f = Fixture::start().await;
    let mut relay = Relay::connect(&mut f).await;
    let first = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let turn = f.session().state("main").unwrap().turn_id.unwrap();
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({
                    "sessionId":f.id,"branchId":"main","mode":"queue","text":"other"
                }),
            )
            .await,
    );
    f.queue_behind_compaction("main").await;
    let pending = f.send("withdraw me").await;
    f.inputs("main", 2).await;
    let sync = f.send("/usage help").await;
    f.peer.accepted(sync).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (params, resume) = relay.next("session.stop").await;
    assert!(params["submissionId"].is_string(), "{params}");
    assert!(params.get("branchId").is_none(), "{params}");
    assert!(params.get("turnId").is_none(), "{params}");
    first.send(Ok(())).unwrap();
    let next = f.call().await;
    f.peer.ended(1).await;
    f.peer.updates.clear();
    f.peer.wait_update(|u| u["state"] == "running").await;
    assert_ne!(
        f.session().state("main").unwrap().turn_id,
        Some(turn.clone())
    );
    resume.send(()).unwrap();
    let (params, resume) = relay.next("session.stop").await;
    assert_eq!(params["turnId"], turn);
    assert_eq!(params["branchId"], "main");
    resume.send(()).unwrap();
    assert_eq!(f.peer.reply(pending).await["error"]["code"], -32800);
    f.queue_behind_compaction("main").await;
    let queued = f.send("after stop").await;
    f.inputs("main", 3).await;
    next.send(Ok(()))
        .expect("the other client must keep running");
    f.peer.accepted(queued).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(2).await;
    assert!(
        !branch_events(&f.session(), "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
    );
    f.finish().await;
    relay.forward.await.unwrap();
}

enum Failure {
    InterruptedBeforeReconnect,
    InterruptedAcrossReconnect,
    Uninterrupted,
}

async fn rejoin(f: &Fixture, listener: &UnixListener) -> tokio::task::JoinHandle<()> {
    let (mut client, _) = settled("gateway reconnect", listener.accept())
        .await
        .unwrap();
    let mut native = UnixStream::connect(f.server.unix_path.as_ref().unwrap())
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut client, &mut native).await;
    })
}

async fn hold_prepared(f: &mut Fixture) -> Reply {
    let session = f.session();
    let through = session.idle("main").await.unwrap();
    assert!(crate::host_config::prepared(&session, "main", through).await);
    f.call().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_a_running_turn_started_in_a_prepared_batch() {
    let mut f = Fixture::start().await;
    let call = hold_prepared(&mut f).await;
    f.peer
        .wait_update(|u| u["sessionUpdate"] == "user_message")
        .await;
    f.reconnect().await;
    assert!(f.peer.updates.iter().any(|u| u["state"] == "running"));
    assert!(
        !f.peer
            .updates
            .iter()
            .any(|u| u["sessionUpdate"] == "user_message")
    );
    call.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_after_only_the_start_of_a_prepared_batch() {
    let mut f = Fixture::start().await;
    let relay = Relay::start(&mut f, true).await;
    let call = hold_prepared(&mut f).await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    relay.forward.abort();
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    let forward = rejoin(&f, &relay.listener).await;
    f.peer
        .wait_update(|u| u["sessionUpdate"] == "user_message")
        .await;
    call.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    for (field, expected) in [("state", "running"), ("sessionUpdate", "user_message")] {
        assert_eq!(
            f.peer
                .updates
                .iter()
                .filter(|u| u[field] == expected)
                .count(),
            1
        );
    }
    f.finish().await;
    forward.await.unwrap();
}

async fn disconnect_during_failure(failure: Failure) {
    let interrupted = !matches!(failure, Failure::Uninterrupted);
    let mut f = Fixture::start().await;
    let relay = Relay::connect(&mut f).await;
    let call = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    relay.forward.abort();
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    let session = f.session();
    let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
        &f.id,
        "main",
        "step/model-output-end",
    );
    call.send(Err(HostError::failed("driver failed"))).unwrap();
    settled("model failure before turn end", gate.arrived()).await;
    if interrupted {
        let turn = session.state("main").unwrap().turn_id.unwrap();
        session
            .line("main")
            .unwrap()
            .service::<dim_agent_capabilities::agent_loop::AgentLoop>()
            .unwrap()
            .stop_turn(turn, "interrupt".into())
            .unwrap()
            .unwrap();
    }
    let mut end = matches!(failure, Failure::InterruptedAcrossReconnect).then(|| {
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/end")
    });
    gate.release();
    if let Some(end) = &mut end {
        settled("turn end held after interrupt publication", end.arrived()).await;
        f.peer.updates.clear();
    } else {
        session.idle("main").await.unwrap();
    }
    let pending = end.map(|end| (end, next_switch(&f.id)));
    let forward = rejoin(&f, &relay.listener).await;
    if let Some((end, switched)) = pending {
        switched.await;
        f.peer.ok("session/list", json!({})).await;
        assert_eq!(f.peer.config_updates(), 0);
        assert!(!f.peer.updates.iter().any(|u| u["state"] == "idle"));
        end.release();
    }
    f.peer.ended(1).await;
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnEnd(d)
        if matches!(d.outcome, dim_agent_types::TurnOutcome::Failed {..})))
    );
    let idle = f
        .peer
        .updates
        .iter()
        .find(|u| u["state"] == "idle")
        .unwrap();
    assert_eq!(
        idle["stopReason"],
        if interrupted { "cancelled" } else { "error" },
        "{idle}"
    );
    if !interrupted {
        assert_eq!(idle["error"]["message"], "driver failed");
    }
    f.peer.ok("session/list", json!({})).await;
    f.finish().await;
    forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_recovers_the_interrupt_before_a_failed_end() {
    disconnect_during_failure(Failure::InterruptedBeforeReconnect).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_recovers_an_interrupt_before_a_live_failure() {
    disconnect_during_failure(Failure::InterruptedAcrossReconnect).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_preserves_a_failure_without_an_interrupt() {
    disconnect_during_failure(Failure::Uninterrupted).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_before_stop_arrives_stays_an_error() {
    let mut f = Fixture::start().await;
    let mut relay = Relay::connect(&mut f).await;
    let call = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (params, resume) = relay.next("session.stop").await;
    let turn = f.session().state("main").unwrap().turn_id.unwrap();
    assert_eq!(params["turnId"], turn);
    call.send(Err(HostError::failed("failure before stop")))
        .unwrap();
    f.peer.ended(1).await;
    let idle = f
        .peer
        .updates
        .iter()
        .find(|u| u["state"] == "idle")
        .unwrap();
    assert_eq!(idle["stopReason"], "error", "{idle}");
    assert_eq!(idle["error"]["message"], "failure before stop");
    resume.send(()).unwrap();
    f.peer.ok("session/list", json!({})).await;
    assert!(
        !branch_events(&f.session(), "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_respects_an_undispatched_native_branch_stop() {
    let mut f = Fixture::start().await;
    let _call = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let session = f.session();
    let turn = session.state("main").unwrap().turn_id.unwrap();
    let mut legacy = Client::new_version(&f.server, false, 3).await;
    let mut targeted = Client::new_version(&f.server, false, 3).await;
    let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
        &f.id,
        "main",
        "stop/interrupt",
    );
    let first = legacy
        .send(
            "session.stop",
            json!({"sessionId":f.id,"branchId":"main","reason":"first stop"}),
        )
        .await;
    settled("branch stop committed", gate.arrived()).await;
    let repeated = targeted
        .rpc(
            "session.stop",
            json!({"sessionId":f.id,"branchId":"main","turnId":turn,"reason":"late"}),
        )
        .await;
    assert_eq!(repeated["result"], json!({"stopped":false}));
    gate.release();
    let reply = legacy.response(first).await;
    let sequence = reply["result"]["sequence"].as_u64().unwrap();
    assert_eq!(reply["result"], json!({"sequence":sequence}));
    let events = branch_events(&session, "main", ..).await.unwrap();
    let reasons: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::StopInterrupt(stop) => Some(stop.reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, ["first stop"]);
    let end = events.iter().find_map(|event| match &event.kind {
        EventKind::TurnEnd(end) if end.turn_id == turn => Some(&end.outcome),
        _ => None,
    });
    assert_eq!(
        end,
        Some(&dim_agent_types::TurnOutcome::Cancelled {
            reason: "first stop".into(),
        })
    );
    f.peer.ended(1).await;

    let next = f.send("next").await;
    f.peer.accepted(next).await;
    let _next = f.call().await;
    let next_turn = session.state("main").unwrap().turn_id.unwrap();
    assert_ne!(turn, next_turn);
    let reply = targeted
        .rpc(
            "session.stop",
            json!({"sessionId":f.id,"branchId":"main","turnId":next_turn}),
        )
        .await;
    assert_eq!(reply["result"]["stopped"], true);
    f.peer.ended(2).await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_can_cancel_a_shared_compaction_during_model_resolution() {
    use super::super::super::branch_context::{CompactionGate, launch_context};

    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut owner = Peer::connect(&server).await;
    owner.initialize().await;
    let home = temp_dir("acp-compact-");
    let opened = owner.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    owner.ok("session/prompt", prompt(id, "hello")).await;
    owner.ended(1).await;
    owner
        .wait_update(|u| u["sessionUpdate"] == "usage_update")
        .await;
    gate.hold_resolution.store(true, Ordering::SeqCst);
    owner.ok("session/prompt", prompt(id, "/compact")).await;
    settled("resolving the compaction model", gate.ready.notified()).await;

    resume_and_cancel_shared_compaction(&server, id, home.path(), false).await;
    owner.ended(2).await;
    assert_eq!(owner.updates.last().unwrap()["stopReason"], "cancelled");
    owner.ended(3).await;
    owner.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

async fn resume_and_cancel_shared_compaction(
    server: &RunningServer,
    id: &str,
    cwd: &std::path::Path,
    started: bool,
) {
    let (mut peer, mut relay) = Relay::open(server, false).await;
    peer.ok("session/resume", json!({"sessionId":id,"cwd":cwd}))
        .await;
    let states: Vec<_> = peer
        .updates
        .iter()
        .filter_map(|u| u["state"].as_str())
        .collect();
    assert_eq!(states, [if started { "running" } else { "idle" }]);
    peer.updates.clear();
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    let (_, compact) = relay.next("session.context.compact").await;
    compact.send(()).unwrap();
    peer.notify("session/cancel", json!({"sessionId":id})).await;
    let (_, stop) = relay.next("session.stop").await;
    stop.send(()).unwrap();
    peer.ended(1).await;
    assert_eq!(peer.updates.last().unwrap()["stopReason"], "cancelled");
    let next = peer.ok("session/prompt", prompt(id, "after cancel")).await;
    assert!(next["messageId"].is_string());
    peer.ended(2).await;
    assert_eq!(peer.updates.last().unwrap()["stopReason"], "end_turn");
    peer.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_finds_an_accepted_compaction_before_the_last_turn_ended() {
    resume_after_targeted_stop(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_finds_a_running_compaction_before_the_last_turn_ended() {
    resume_after_targeted_stop(true).await;
}

async fn resume_after_targeted_stop(started: bool) {
    use super::super::super::{
        branch_context::{CompactionGate, launch_context},
        collaboration::GateTools,
    };
    let tools = GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let gate = Arc::new(CompactionGate {
        tools: Some(tools.clone()),
        ..Default::default()
    });
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let home = temp_dir("acp-shared-");
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.path(),"tools":["hold"],"permissionPolicy":{"allowedTools":["hold"]},
                "model":{"provider":"mock","modelId":"initial"}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let branch = json!({"sessionId":id,"branchId":"main"});
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let input = |text: &str| json!({"sessionId":id,"branchId":"main","text":text,"mode":"queue"});
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc("session.submit", input(&"hello ".repeat(24)))
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
    }
    assert_ok(&client.rpc("session.submit", input("tool:hold {}")).await);
    settled("tool before compaction", tools.started()).await;
    let turn = session.state("main").unwrap().turn_id.unwrap();
    gate.hold_resolution.store(!started, Ordering::SeqCst);
    let compact = client.send("session.context.compact", branch.clone()).await;
    let command = loop {
        let notice = client.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "context" && event["name"] == "compact" {
            break event["sequence"].as_u64().unwrap();
        }
    };
    if started {
        tools.add_permits(1);
        settled("manual compaction", gate.ready.notified()).await;
    }
    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId":id,"branchId":"main","turnId":turn}),
        )
        .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    if !started {
        settled("manual compaction", gate.ready.notified()).await;
    }
    resume_and_cancel_shared_compaction(&server, id, home.path(), started).await;
    assert!(client.response(compact).await["error"].is_object());
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::ContextCompaction(d)
        if d.command == Some(command) && d.start.is_some() == started
        && matches!(d.outcome, dim_agent_types::ContextCompactionResult::Cancelled { .. })))
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_compaction_skips_an_oversized_previous_turn() {
    use super::super::super::{
        branch_context::{CompactionGate, launch_context},
        history_window::{Plan, StreamingModel, turn},
    };

    let model = Arc::new(StreamingModel::default());
    let gate = Arc::new(CompactionGate {
        model: Some(model.clone()),
        ..Default::default()
    });
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let home = private_temp_dir("acp-compact-");
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.path(),"tools":[],"model":{"provider":"mock","modelId":"initial"}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let text = "hello ".repeat(24);
    for _ in 0..3 {
        turn(&mut client, &model, id, &text, Plan::Chunks(1)).await;
    }
    let oversized = Plan::Huge(17 * 1024 * 1024);
    turn(&mut client, &model, id, "last", oversized).await;
    gate.proceed.notify_one();
    let branch = json!({"sessionId":id,"branchId":"main"});
    let compact = client.rpc("session.context.compact", branch.clone()).await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    assert_ok(&client.rpc("session.idle", branch).await);

    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("session/resume", json!({"sessionId":id,"cwd":home.path()}))
        .await;
    let states: Vec<_> = peer
        .updates
        .iter()
        .filter_map(|u| u["state"].as_str())
        .collect();
    assert_eq!(states, ["idle"]);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

struct OrderedRelay {
    _dir: tempfile::TempDir,
    listener: Arc<UnixListener>,
    forward: tokio::task::JoinHandle<()>,
    calls: mpsc::UnboundedReceiver<(Value, oneshot::Sender<()>)>,
    responses: mpsc::UnboundedReceiver<Value>,
    delay_until_lookup: Arc<AtomicBool>,
    hold_opener: Arc<AtomicBool>,
    hold_receipt: Arc<AtomicBool>,
}

impl OrderedRelay {
    async fn connect(f: &mut Fixture) -> Self {
        let dir = private_temp_dir("acp-ordered-stop-");
        let endpoint = dir.path().join("relay");
        let listener = Arc::new(UnixListener::bind(&endpoint).unwrap());
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let relay = Self::listen(f, dir, listener);
        let mut peer = Peer::connect_to(endpoint, None).await;
        peer.initialize().await;
        std::mem::swap(&mut f.peer, &mut peer);
        peer.finish().await;
        f.attach().await;
        f.peer.updates.clear();
        relay
    }

    fn listen(f: &Fixture, dir: tempfile::TempDir, listener: Arc<UnixListener>) -> Self {
        let (send, calls) = mpsc::unbounded_channel();
        let (resp_tx, responses) = mpsc::unbounded_channel();
        let delay_until_lookup = Arc::new(AtomicBool::new(false));
        let delay = delay_until_lookup.clone();
        let hold_receipt = Arc::new(AtomicBool::new(false));
        let hold = hold_receipt.clone();
        let hold_opener = Arc::new(AtomicBool::new(false));
        let first = hold_opener.clone();
        let server = f.server.unix_path.clone().unwrap();
        let accept = listener.clone();
        let forward = tokio::spawn(async move {
            let (mut client, _) = accept.accept().await.unwrap();
            let mut native = UnixStream::connect(server).await.unwrap();
            let (read, mut replies) = client.split();
            let (responses_in, mut write) = native.split();
            let (to_upstream, mut upstream_rx) = mpsc::unbounded_channel::<String>();
            let requests = async {
                let mut lines = BufReader::new(read).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if matches!(
                        frame["method"].as_str(),
                        Some("session.submit" | "session.stop")
                    ) {
                        let (resume, wait) = oneshot::channel();
                        send.send((frame, resume)).unwrap();
                        let to_upstream = to_upstream.clone();
                        tokio::spawn(async move {
                            if wait.await.is_ok() {
                                let _ = to_upstream.send(line);
                            }
                        });
                    } else {
                        let _ = to_upstream.send(line);
                    }
                }
            };
            let writer = async {
                while let Some(line) = upstream_rx.recv().await {
                    if write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let downstream = async {
                let mut lines = BufReader::new(responses_in).lines();
                let mut deferred = Vec::new();
                let mut opener = None;
                let mut held = None;
                while let Some(line) = lines.next_line().await.unwrap() {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if first.load(Ordering::SeqCst) {
                        if opener.is_none() && frame["result"]["inserted"] == true {
                            opener = Some(line);
                            resp_tx.send(frame).unwrap();
                            continue;
                        }
                    } else if let Some(receipt) = opener.take() {
                        replies
                            .write_all(format!("{receipt}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                    if hold.load(Ordering::SeqCst) {
                        if frame["result"]["inserted"].is_boolean()
                            && frame["result"].get("status").is_none()
                        {
                            assert!(held.replace(line).is_none());
                            resp_tx.send(frame).unwrap();
                            continue;
                        }
                    } else if let Some(receipt) = held.take() {
                        replies
                            .write_all(format!("{receipt}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                    if delay.load(Ordering::SeqCst) {
                        if frame.get("id").is_none() {
                            deferred.push(line);
                            continue;
                        }
                        if frame["result"]["status"] == "accepted"
                            && frame["result"]["state"] == "released"
                        {
                            delay.store(false, Ordering::SeqCst);
                        }
                    }
                    if !delay.load(Ordering::SeqCst) {
                        for notice in deferred.drain(..) {
                            replies
                                .write_all(format!("{notice}\n").as_bytes())
                                .await
                                .unwrap();
                        }
                    }
                    if frame.get("id").is_some() {
                        let _ = resp_tx.send(frame);
                    }
                    if replies
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            tokio::select! {
                _ = requests => {},
                _ = writer => {},
                _ = downstream => {},
            }
        });
        Self {
            _dir: dir,
            listener,
            forward,
            calls,
            responses,
            delay_until_lookup,
            hold_opener,
            hold_receipt,
        }
    }

    async fn next(&mut self, method: &str) -> (Value, oneshot::Sender<()>) {
        let (frame, resume) = tokio::time::timeout(Duration::from_secs(30), self.calls.recv())
            .await
            .unwrap_or_else(|_| panic!("missing {method}"))
            .unwrap();
        assert_eq!(frame["method"], method, "{frame}");
        (frame, resume)
    }

    async fn response_for(&mut self, id: &Value) -> Value {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let frame = self.responses.recv().await.unwrap();
                if &frame["id"] == id {
                    return frame;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing response for {id}"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unkeyed_cancel_when_stop_arrives_first_and_text_resends() {
    let mut f = Fixture::start().await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let from = f.session().sequence("main").unwrap();
    let params = json!({"sessionId":f.id,"prompt":[{"type":"text","text":"reuse"}]});
    let req = f.peer.send("session/prompt", params.clone()).await;
    let (submit, release_submit) = relay.next("session.submit").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (stop, release_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":f.id,"submissionId":submit["params"]["submissionId"]})
    );
    release_stop.send(()).unwrap();
    let stop_reply = relay.response_for(&stop["id"]).await;
    assert_eq!(
        stop_reply["result"],
        json!({"stopped":true,"outcome":"refused"})
    );
    release_submit.send(()).unwrap();
    let submit_reply = relay.response_for(&submit["id"]).await;
    assert_eq!(
        submit_reply["error"]["data"]["appError"],
        "submission_cancelled"
    );
    assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
    assert!(f.calls.try_recv().is_err());
    let cancelled_sid = submit["params"]["submissionId"].as_str().unwrap();
    assert!(
        !branch_events(&f.session(), "main", from + 1..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(
                &e.kind,
                EventKind::InputMessage(d)
                    if d.submission_id.as_deref() == Some(cancelled_sid) || d.user.is_some()
            ))
    );

    let resend = f.peer.send("session/prompt", params).await;
    let (fresh, release_fresh) = relay.next("session.submit").await;
    assert_ne!(
        fresh["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    release_fresh.send(()).unwrap();
    let mid = f.peer.accepted(resend).await;
    assert!(!mid.is_empty());
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_cancel_when_submit_arrives_first() {
    let mut f = Fixture::start().await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let req = f.send("submit-first").await;
    let (submit, release_submit) = relay.next("session.submit").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    release_submit.send(()).unwrap();
    let (stop, release_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":f.id,"submissionId":submit["params"]["submissionId"]})
    );
    let mut call = f.call().await;
    release_stop.send(()).unwrap();
    let stop_reply = relay.response_for(&stop["id"]).await;
    assert_eq!(stop_reply["result"]["stopped"], true, "{stop_reply}");
    assert_eq!(stop_reply["result"]["outcome"], "turnStopped");
    settled("cancelled model call", call.closed()).await;
    assert!(f.peer.reply(req).await["result"]["messageId"].is_string());
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_clients_cancelling_own_message_in_every_stage_spares_other_turn() {
    for stage in ["submitting", "queued", "steered"] {
        let mut f = Fixture::start().await;
        let mut other = Client::new_version(&f.server, false, 3).await;
        assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
        let mut relay = OrderedRelay::connect(&mut f).await;
        assert_ok(
            &other
                .rpc(
                    "session.submit",
                    json!({"sessionId":f.id,"branchId":"main","text":"other-turn"}),
                )
                .await,
        );
        let other_call = f.call().await;
        f.peer.wait_update(|u| u["state"] == "running").await;

        if stage != "steered" {
            f.queue_behind_compaction("main").await;
        }
        let req = f.send(stage).await;
        let (submit, release_submit) = relay.next("session.submit").await;
        match stage {
            "submitting" => {
                f.peer
                    .notify("$/cancel_request", json!({"requestId":req}))
                    .await;
                f.peer.ok("session/list", json!({})).await;
                assert!(relay.calls.try_recv().is_err());
                release_submit.send(()).unwrap();
                let (stop, release_stop) = relay.next("session.stop").await;
                assert_eq!(
                    stop["params"]["submissionId"],
                    submit["params"]["submissionId"]
                );
                release_stop.send(()).unwrap();
                let stop_reply = relay.response_for(&stop["id"]).await;
                assert_eq!(stop_reply["result"]["outcome"], "withdrawn");
                assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
                other_call
                    .send(Ok(()))
                    .expect("other client's turn must stay running");
            }
            "queued" => {
                release_submit.send(()).unwrap();
                let _ = relay.response_for(&submit["id"]).await;
                f.peer.ok("session/list", json!({})).await;
                f.peer
                    .notify("$/cancel_request", json!({"requestId":req}))
                    .await;
                let (stop, release_stop) = relay.next("session.stop").await;
                assert_eq!(
                    stop["params"]["submissionId"],
                    submit["params"]["submissionId"]
                );
                release_stop.send(()).unwrap();
                let stop_reply = relay.response_for(&stop["id"]).await;
                assert_eq!(stop_reply["result"]["outcome"], "withdrawn");
                assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
                other_call
                    .send(Ok(()))
                    .expect("other client's turn must stay running");
            }
            "steered" => {
                assert_eq!(submit["params"]["mode"], "steer");
                f.peer
                    .notify("$/cancel_request", json!({"requestId":req}))
                    .await;
                f.peer.ok("session/list", json!({})).await;
                release_submit.send(()).unwrap();
                let submit_reply = relay.response_for(&submit["id"]).await;
                let input_id = submit_reply["result"]["event"]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let (stop, release_stop) = relay.next("session.stop").await;
                assert_eq!(
                    stop["params"]["submissionId"],
                    submit["params"]["submissionId"]
                );
                release_stop.send(()).unwrap();
                let stop_reply = relay.response_for(&stop["id"]).await;
                assert_eq!(
                    stop_reply["result"],
                    json!({"stopped":false,"outcome":"none"})
                );
                assert_eq!(f.peer.accepted(req).await, input_id);
                other_call
                    .send(Ok(()))
                    .expect("other client's turn must stay running");
                f.call()
                    .await
                    .send(Ok(()))
                    .expect("steered turn must finish normally");
            }
            _ => unreachable!(),
        }
        f.peer.ended(1).await;
        assert_eq!(
            f.peer.updates.last().unwrap()["stopReason"],
            "end_turn",
            "stage={stage}"
        );
        assert!(
            !branch_events(&f.session(), "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
        );
        if stage != "steered" {
            f.peer.compaction_unavailable().await;
        }
        drop(other);
        f.finish().await;
        relay.forward.await.unwrap();
    }

    let mut f = Fixture::start().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut gate =
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/start");
    let req = f.send("mine-released").await;
    let (submit, release_submit) = relay.next("session.submit").await;
    release_submit.send(()).unwrap();
    assert!(!f.peer.accepted(req).await.is_empty());
    settled("turn start held", gate.arrived()).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (stop, release_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":f.id,"submissionId":submit["params"]["submissionId"]})
    );
    gate.release();
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","text":"other-after-release"}),
            )
            .await,
    );
    let other_call = f.call().await;
    release_stop.send(()).unwrap();
    let stop_reply = relay.response_for(&stop["id"]).await;
    assert_eq!(
        stop_reply["result"],
        json!({"stopped":false,"outcome":"none"})
    );
    other_call
        .send(Ok(()))
        .expect("late opening submission stop must not cancel another client's turn");
    f.peer.ended(2).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    assert!(
        !branch_events(&f.session(), "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_after_release_before_turn_start_stops_opened_turn() {
    let mut f = Fixture::start().await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut gate =
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/start");
    let req = f.send("prestart").await;
    let (submit, release_submit) = relay.next("session.submit").await;
    release_submit.send(()).unwrap();
    assert!(!f.peer.accepted(req).await.is_empty());
    settled("turn start held", gate.arrived()).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (stop, release_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":f.id,"submissionId":submit["params"]["submissionId"]})
    );
    gate.release();
    release_stop.send(()).unwrap();
    let stop_reply = relay.response_for(&stop["id"]).await;
    assert_eq!(stop_reply["result"]["stopped"], true, "{stop_reply}");
    assert_eq!(stop_reply["result"]["outcome"], "turnStopped");
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_queued_prompt_during_manual_compaction_keeps_compaction_running() {
    use super::super::super::branch_context::{CompactionGate, launch_context};

    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let home = temp_dir("acp-compact-cancel-msg-");
    let opened = peer.ok("session/new", json!({"cwd":home.path()})).await;
    let id = opened["sessionId"].as_str().unwrap();
    for n in 1..=3 {
        peer.ok("session/prompt", compaction_prompt(id, n, 160))
            .await;
        peer.ended(n).await;
    }
    peer.updates.clear();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let from = session.sequence("main").unwrap();
    peer.ok("session/prompt", prompt(id, "/compact")).await;
    settled("compaction started", gate.ready.notified()).await;
    let waiting = peer
        .send("session/prompt", prompt(id, "cancel-during-compact"))
        .await;
    let mut dispatched = session.dispatch_watch("main").unwrap();
    settled("waiting input queued", async {
        loop {
            if branch_events(&session, "main", from + 1..)
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputMessage(d) if d.user.is_some()))
            {
                break;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
    peer.ok("session/list", json!({})).await;
    peer.notify("$/cancel_request", json!({"requestId":waiting}))
        .await;
    assert_eq!(peer.reply(waiting).await["error"]["code"], -32800);
    gate.proceed.notify_one();
    peer.ended(1).await;
    assert_eq!(peer.updates.last().unwrap()["stopReason"], "end_turn");
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", from + 1..).await.unwrap();
    assert!(
        !events.iter().any(|e| matches!(
            e.kind,
            EventKind::StopInterrupt(_) | EventKind::TurnStart(_)
        )),
        "cancelled message must not stop compaction or open a turn: {events:?}"
    );
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusal_after_disconnect_blocks_only_the_live_connection() {
    let mut f = Fixture::start().await;
    let mut original = None;
    for _ in 0..3 {
        let mut relay = OrderedRelay::connect(&mut f).await;
        let req = f.send("lost").await;
        let (submit, held) = relay.next("session.submit").await;
        let sid = &submit["params"]["submissionId"];
        assert_eq!(original.get_or_insert_with(|| sid.clone()), sid);
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
        f.peer.ok("session/list", json!({})).await;
        assert!(relay.calls.try_recv().is_err());
        relay.forward.abort();
        assert!(relay.forward.await.unwrap_err().is_cancelled());
        drop(held);
        let mut relay = OrderedRelay::listen(&f, relay._dir, relay.listener);
        let (stop, send) = relay.next("session.stop").await;
        assert_eq!(&stop["params"]["submissionId"], sid);
        send.send(()).unwrap();
        assert_eq!(
            relay.response_for(&stop["id"]).await["result"]["outcome"],
            "refused"
        );
        assert_eq!(
            f.peer.reply(req).await["error"]["data"]["code"],
            "submission_unknown"
        );
        let retry = f.send("lost").await;
        let (same, send) = relay.next("session.submit").await;
        assert_eq!(&same["params"]["submissionId"], sid);
        send.send(()).unwrap();
        assert_eq!(
            f.peer.reply(retry).await["error"]["data"]["nativeAppError"],
            "submission_cancelled"
        );
        assert!(f.inputs("main", 0).await.is_empty());
        assert!(f.calls.try_recv().is_err());
        f = f.cold_restart().await;
        relay.forward.await.unwrap();
    }
    let mut relay = OrderedRelay::connect(&mut f).await;
    let retry = f.send("lost").await;
    let (submit, send) = relay.next("session.submit").await;
    assert_eq!(submit["params"]["submissionId"], original.unwrap());
    send.send(()).unwrap();
    let mid = f.peer.accepted(retry).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.inputs("main", 1).await, std::slice::from_ref(&mid));
    f = f.cold_restart().await;
    relay.forward.await.unwrap();
    let retry = f.send("lost").await;
    assert_eq!(f.peer.accepted(retry).await, mid);
    assert_eq!(f.inputs("main", 1).await, [mid]);
    assert!(f.calls.try_recv().is_err());
    let fresh = f.send("fresh").await;
    f.peer.accepted(fresh).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.inputs("main", 2).await.len(), 2);
    f.finish().await;
}

async fn check_other_turn(
    f: &mut Fixture,
    other: &mut Client,
    from: u64,
    attached: bool,
    promoted: &[String],
) {
    let session = f.session();
    let before = session.sequence("main").unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let reply = other
        .rpc(
            "session.submit",
            json!({"sessionId":f.id,"branchId":"main","text":"other-follow-up"}),
        )
        .await;
    assert_ok(&reply);
    let mid = reply["result"]["event"]["id"].as_str().unwrap();
    f.call()
        .await
        .send(Ok(()))
        .expect("other client stays running");
    if attached {
        f.peer.ended_after_message(mid).await;
    }
    settled("other finished", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", from + 1..).await.unwrap();
    let mut users = std::collections::HashMap::new();
    let mut consumed = Vec::new();
    let mut requests = Vec::new();
    let mut completed = false;
    for event in &events {
        match &event.kind {
            EventKind::InputMessage(input) => {
                if let Some(user) = &input.user {
                    users.insert(event.id.as_str(), user);
                }
            }
            EventKind::InputConsumed(input) => {
                if let Some(user) = users.get(input.input_id.as_str()) {
                    consumed.push((event.sequence > before, input.input_id.as_str(), *user));
                }
            }
            EventKind::ModelCall(call) => {
                let messages = serde_json::to_string(&call.request.messages).unwrap();
                requests.push((
                    event.sequence > before,
                    messages.contains("other-follow-up"),
                    messages.contains("cancelled-prompt"),
                ));
            }
            EventKind::TurnEnd(end) if event.sequence > before => {
                completed = matches!(end.outcome, dim_agent_types::TurnOutcome::Completed { .. });
            }
            _ => {}
        }
    }
    assert!(completed, "other client's turn did not complete");
    assert_eq!(
        (consumed, requests),
        (vec![(true, mid, users[mid])], vec![(true, true, false)]),
        "user inputs and model requests (after follow-up, includes other, includes cancelled)"
    );
    for id in promoted {
        assert!(
            events.iter().any(|e| matches!(
                &e.kind, EventKind::InputDeleted(d) if &d.input_id == id && e.sequence <= before
            )),
            "promoted input {id} not deleted before follow-up"
        );
    }
}

#[tokio::test]
async fn close_timeout_keeps_an_unkeyed_prompt_in_checks_out_of_the_model() {
    let gate = Arc::new(super::super::super::stop_submission::SubmitGate::default());
    let mut f = Fixture::start_with(|builder| gate.install(builder)).await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let from = f.session().sequence("main").unwrap();
    let (mut entered, proceed) = gate.hold();
    let req = f
        .peer
        .send(
            "session/prompt",
            json!({
                "sessionId":f.id,"prompt":[{"type":"text","text":"cancelled-prompt"}]
            }),
        )
        .await;
    let (submit, send) = relay.next("session.submit").await;
    send.send(()).unwrap();
    settled("submit check started", entered.recv())
        .await
        .unwrap();
    gate.clear();
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(
        f.peer.reply(req).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(f.peer.reply(close).await["error"]["code"], -32001);
    f.peer.ok("session/list", json!({})).await;
    let (stop, send) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    send.send(()).unwrap();
    assert_eq!(
        relay.response_for(&stop["id"]).await["result"]["outcome"],
        "refused"
    );
    proceed.add_permits(1);
    let receipt = relay.response_for(&submit["id"]).await;
    if receipt["result"]["inserted"] == true {
        f.call().await.send(Ok(())).unwrap();
        f.peer.ended(1).await;
    }
    let written = f.inputs("main", 0).await;
    check_other_turn(&mut f, &mut other, from, true, &[]).await;
    assert_eq!(receipt["error"]["data"]["appError"], "submission_cancelled");
    assert!(written.is_empty());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn close_timeout_refuses_the_submit_still_in_checks() {
    let gate = Arc::new(super::super::super::stop_submission::SubmitGate::default());
    let mut f = Fixture::start_with(|builder| gate.install(builder)).await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let (mut entered, proceed) = gate.hold();
    let req = f.send("blocked").await;
    let (submit, send) = relay.next("session.submit").await;
    let sid = &submit["params"]["submissionId"];
    send.send(()).unwrap();
    settled("submit check started", entered.recv())
        .await
        .unwrap();
    gate.clear();
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(
        f.peer.reply(req).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(f.peer.reply(close).await["error"]["code"], -32001);
    let (stop, send) = relay.next("session.stop").await;
    assert_eq!(&stop["params"]["submissionId"], sid);
    send.send(()).unwrap();
    assert_eq!(
        relay.response_for(&stop["id"]).await["result"]["outcome"],
        "refused"
    );
    proceed.add_permits(1);
    assert_eq!(
        relay.response_for(&submit["id"]).await["error"]["data"]["appError"],
        "submission_cancelled"
    );
    let retry = f.send("blocked").await;
    let (same, send) = relay.next("session.submit").await;
    assert_eq!(&same["params"]["submissionId"], sid);
    send.send(()).unwrap();
    assert_eq!(
        f.peer.reply(retry).await["error"]["data"]["nativeAppError"],
        "submission_cancelled"
    );
    assert!(f.inputs("main", 0).await.is_empty());
    assert!(f.calls.try_recv().is_err());
    let next = f.send("after").await;
    relay.next("session.submit").await.1.send(()).unwrap();
    let mid = f.peer.accepted(next).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert_eq!(f.inputs("main", 1).await, [mid]);
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    relay.next("session.stop").await.1.send(()).unwrap();
    assert!(f.peer.reply(close).await["result"].is_object());
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn same_key_retries_join_after_repeated_withdrawals_and_reconnect() {
    let mut f = Fixture::start().await;
    let hold = f.hold().await;
    f.queue_behind_compaction("main").await;
    let mut deleted = Vec::new();
    for expected in 2..=4 {
        let req = f.send("one-key").await;
        let current = f.inputs("main", expected).await;
        assert_eq!(current.len(), expected);
        let mid = current.last().unwrap().clone();
        assert!(!deleted.contains(&mid));
        f.peer
            .notify("$/cancel_request", json!({"requestId":req}))
            .await;
        assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
        deleted.push(mid);
        if expected == 3 {
            f.reconnect().await;
        }
    }
    let req = f.send("one-key").await;
    let joined = f.send("one-key").await;
    let written = f.inputs("main", 5).await;
    f.peer.ok("session/list", json!({})).await;
    hold.send(Ok(())).unwrap();
    let mid = f.peer.accepted(req).await;
    assert_eq!(f.peer.accepted(joined).await, mid);
    assert_eq!(written.last(), Some(&mid));
    assert!(!deleted.contains(&mid));
    f.call().await.send(Ok(())).unwrap();
    settled("joined turn complete", f.session().idle("main"))
        .await
        .unwrap();
    f.peer.ended_after_message(&mid).await;
    let mut f = f.cold_restart().await;
    let retry = f.send("one-key").await;
    assert_eq!(f.peer.accepted(retry).await, mid);
    assert_eq!(f.inputs("main", 5).await, written);
    assert!(f.calls.try_recv().is_err());
    let fresh = f.send("fresh").await;
    let latest = f.peer.accepted(fresh).await;
    assert_ne!(latest, mid);
    f.call().await.send(Ok(())).unwrap();
    settled("fresh turn complete", f.session().idle("main"))
        .await
        .unwrap();
    f.peer.ended_after_message(&latest).await;
    assert_eq!(f.inputs("main", 6).await.len(), 6);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_in_flight_cancellations_deduplicate_after_unload() {
    let gate = Arc::new(super::super::super::stop_submission::SubmitGate::default());
    let mut f = Fixture::start_with(|builder| gate.install(builder)).await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let first = f.send("first").await;
    relay.next("session.submit").await.1.send(()).unwrap();
    f.peer.accepted(first).await;
    let held = f.call().await;
    f.queue_behind_compaction("main").await;
    let mut deleted = Vec::new();
    for _ in 0..2 {
        let (mut entered, proceed) = gate.hold();
        let req = f.send("one-key").await;
        let (submit, send) = relay.next("session.submit").await;
        send.send(()).unwrap();
        settled("submit check started", entered.recv())
            .await
            .unwrap();
        gate.clear();
        let sid = submit["params"]["submissionId"].clone();
        assert!(!deleted.contains(&sid));
        f.peer
            .notify("$/cancel_request", json!({"requestId":req}))
            .await;
        f.peer.ok("session/list", json!({})).await;
        assert!(relay.calls.try_recv().is_err());
        proceed.add_permits(1);
        let (stop, release) = relay.next("session.stop").await;
        assert_eq!(stop["params"]["submissionId"], sid);
        release.send(()).unwrap();
        assert_eq!(
            relay.response_for(&stop["id"]).await["result"]["outcome"],
            "withdrawn"
        );
        assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
        deleted.push(sid);
    }
    held.send(Ok(())).unwrap();
    f.peer.ended(1).await;
    assert!(f.calls.try_recv().is_err());
    let req = f.send("one-key").await;
    let (fresh, send) = relay.next("session.submit").await;
    assert!(!deleted.contains(&fresh["params"]["submissionId"]));
    send.send(()).unwrap();
    let original = f.peer.accepted(req).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended(2).await;
    let inputs = f.inputs("main", 4).await;
    assert_eq!(inputs.last(), Some(&original));
    let mut f = f.cold_restart().await;
    relay.forward.await.unwrap();
    let retry = f.send("one-key").await;
    let returned = f.peer.accepted(retry).await;
    assert_eq!(returned, original);
    assert!(f.calls.try_recv().is_err());
    assert_eq!(f.inputs("main", 4).await, inputs);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_close_during_concurrent_keyed_submit_preserves_other_clients_turn() {
    let mut f = Fixture::start().await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut other = Peer::observe_files(&f.server, &f.id, &f.store.0).await;
    let req = f.send("shared-key").await;
    let (submit, send_submit) = relay.next("session.submit").await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());

    let new_req = other
        .send("session/prompt", prompt(&f.id, "shared-key"))
        .await;
    let mid = other.accepted(new_req).await;
    let other_call = f.call().await;
    assert_eq!(f.peer.accepted(req).await, mid);

    send_submit.send(()).unwrap();
    let late = relay.response_for(&submit["id"]).await;
    assert_eq!(late["result"]["inserted"], false);
    let closed = f.peer.reply(close).await;
    assert!(closed["result"].is_object(), "{closed}");
    assert!(relay.calls.try_recv().is_err());

    other_call
        .send(Ok(()))
        .expect("other client's turn must stay running");
    other.ended(1).await;
    assert_eq!(other.updates.last().unwrap()["stopReason"], "end_turn");
    other.finish().await;
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disarmed_promoted_submission_does_not_hide_next_opening_cancel() {
    check_promoted_stop(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_promoted_submission_stays_deleted_after_server_restart() {
    check_promoted_stop(true).await;
}

mod default_event;
mod promotions;
mod recovery;
mod v1_image;
use super::super::super::branch_context::{CompactionGate, launch_context_with_store};

async fn before_compaction() -> (Fixture, OrderedRelay, Client, Arc<CompactionGate>) {
    let store = super::super::super::deletion::Store::new();
    let (tx, calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(false)));
    let gate = Arc::new(CompactionGate {
        model: Some(model.clone()),
        ..Default::default()
    });
    let server = launch_context_with_store(Some(gate.clone()), store.config()).await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
    let id = opened["sessionId"].as_str().unwrap().to_owned();
    let mut f = Fixture {
        store,
        model,
        calls,
        server,
        peer,
        id,
    };
    for n in 1..=3 {
        let req = f
            .peer
            .send("session/prompt", compaction_prompt(&f.id, n, 160))
            .await;
        f.peer.accepted(req).await;
        f.peer.ended(n).await;
    }
    let relay = OrderedRelay::connect(&mut f).await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    (f, relay, other, gate)
}

async fn begin_compaction(f: &mut Fixture, gate: &CompactionGate) {
    let compact = f.send("/compact").await;
    f.peer.accepted(compact).await;
    settled("manual compaction started", gate.ready.notified()).await;
}

async fn compacting_fixture() -> (Fixture, OrderedRelay, Client, Arc<CompactionGate>) {
    let (mut f, relay, other, gate) = before_compaction().await;
    begin_compaction(&mut f, &gate).await;
    (f, relay, other, gate)
}

async fn check_promoted_stop(restart: bool) {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let req = f.send("first").await;
    let (first, send_first) = relay.next("session.submit").await;
    send_first.send(()).unwrap();
    let reply = relay.response_for(&first["id"]).await;
    let input_id = reply["result"]["event"]["id"].as_str().unwrap().to_owned();
    f.peer.ok("session/list", json!({})).await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":req}))
        .await;
    let (stop, send_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    let promoted = other
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":f.id,"branchId":"main","inputId":input_id,
                "steer":{"content":[{"type":"text","text":"first edited"}]}
            }),
        )
        .await;
    assert_ok(&promoted);
    assert_eq!(
        f.peer.accepted(req).await,
        promoted["result"]["steer"]["inputId"]
    );
    send_stop.send(()).unwrap();
    let stopped = relay.response_for(&stop["id"]).await;
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    gate.proceed.notify_one();
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");

    if restart {
        drop(other);
        f.peer.finish().await;
        relay.forward.await.unwrap();
        f.server.shutdown();
        f.server.join().await.unwrap();
        f.server = launch_context_with_store(None, f.store.config()).await;
        f.peer = Peer::connect(&f.server).await;
        f.peer.initialize().await;
        f.attach().await;
        let session = f.session();
        session.idle("main").await.unwrap();
        let events = branch_events(&session, "main", from + 1..).await.unwrap();
        let released = promoted["result"]["steer"]["inputId"].as_str().unwrap();
        assert!(events.iter().any(|e| matches!(
            &e.kind, EventKind::InputApplied(d) if d.input_id == released
        )));
        assert!(events.iter().any(|e| matches!(
            &e.kind, EventKind::InputDeleted(d) if d.input_id == released
        )));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.kind, EventKind::TurnStart(_) | EventKind::ModelStart(_)))
        );
        f.finish().await;
        return;
    }
    f.model.1.store(true, Ordering::SeqCst);
    let mut start =
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/start");
    let b = f.send("second").await;
    let (second, send_second) = relay.next("session.submit").await;
    send_second.send(()).unwrap();
    f.peer.accepted(b).await;
    settled("second turn start", start.arrived()).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (next_stop, send_next_stop) = relay.next("session.stop").await;
    assert_eq!(
        next_stop["params"]["submissionId"],
        second["params"]["submissionId"]
    );
    start.release();
    let mut call = f.call().await;
    send_next_stop.send(()).unwrap();
    let result = relay.response_for(&next_stop["id"]).await;
    assert_eq!(result["result"]["outcome"], "turnStopped", "{result}");
    settled("second turn cancelled", call.closed()).await;
    f.peer.ended(2).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_reconnect_lookup_stops_released_prompt_on_real_server() {
    let mut f = Fixture::start().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let dir = private_temp_dir("acp-lookup-reconnect-");
    let endpoint = dir.path().join("relay");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server_path = f.server.unix_path.clone().unwrap();
    let (cut_tx, mut cut_rx) = oneshot::channel::<()>();
    let (held_tx, mut held_rx) = mpsc::unbounded_channel::<(Value, oneshot::Sender<()>)>();
    let forward = tokio::spawn(async move {
        for round in 0..2 {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut native = UnixStream::connect(&server_path).await.unwrap();
            let (read, mut replies) = client.split();
            let (responses_in, mut write) = native.split();
            let (to_upstream, mut upstream_rx) = mpsc::unbounded_channel::<String>();
            let held_tx = held_tx.clone();
            let requests = async {
                let mut lines = BufReader::new(read).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if round == 1
                        && matches!(
                            frame["method"].as_str(),
                            Some("session.input_lookup" | "session.stop")
                        )
                    {
                        let (resume, wait) = oneshot::channel();
                        held_tx.send((frame, resume)).unwrap();
                        let to_upstream = to_upstream.clone();
                        tokio::spawn(async move {
                            if wait.await.is_ok() {
                                let _ = to_upstream.send(line);
                            }
                        });
                    } else {
                        let _ = to_upstream.send(line);
                    }
                }
            };
            let writer = async {
                while let Some(line) = upstream_rx.recv().await {
                    if write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let downstream = async {
                let mut lines = BufReader::new(responses_in).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    if replies
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            if round == 0 {
                tokio::select! {
                    _ = &mut cut_rx => {},
                    _ = requests => {},
                    _ = writer => {},
                    _ = downstream => {},
                }
            } else {
                tokio::select! {
                    _ = requests => {},
                    _ = writer => {},
                    _ = downstream => {},
                }
            }
        }
    });
    let mut peer = Peer::connect_to(endpoint, None).await;
    peer.initialize().await;
    std::mem::swap(&mut f.peer, &mut peer);
    peer.finish().await;
    f.attach().await;
    f.peer.updates.clear();

    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","text":"first-turn"}),
            )
            .await,
    );
    let first_call = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.queue_behind_compaction("main").await;
    let queued_req = f.send("queued-b").await;
    let session = f.session();
    let mut dispatched = session.dispatch_watch("main").unwrap();
    settled("queued prompt written", async {
        loop {
            if branch_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.kind, EventKind::InputMessage(d) if d.user.is_some() && d.mode != Some(dim_agent_types::InputMode::Append)))
                .count()
                >= 2
            {
                break;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
    f.peer.ok("session/list", json!({})).await;

    cut_tx.send(()).unwrap();
    let (lookup, release_lookup) = settled("reconnect lookup held", held_rx.recv())
        .await
        .unwrap();
    assert_eq!(lookup["method"], "session.input_lookup", "{lookup}");
    let target_sid = lookup["params"]["submissionId"]
        .as_str()
        .unwrap()
        .to_owned();
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    let _ = first_call.send(Ok(()));
    let mut second_call = f.call().await;
    assert!(!f.peer.accepted(queued_req).await.is_empty());
    let mut saw_target = false;
    for _ in 0..2 {
        let (frame, release) = settled("held stop after release", held_rx.recv())
            .await
            .unwrap();
        assert_eq!(frame["method"], "session.stop", "{frame}");
        if frame["params"]["submissionId"].as_str() == Some(target_sid.as_str()) {
            saw_target = true;
            assert!(frame["params"].get("branchId").is_none(), "{frame}");
            assert!(frame["params"].get("turnId").is_none(), "{frame}");
        }
        release.send(()).unwrap();
        if saw_target {
            break;
        }
    }
    assert!(saw_target, "missing submissionId stop for {target_sid}");
    release_lookup.send(()).unwrap();
    settled("released prompt stopped", second_call.closed()).await;
    f.peer.ended(2).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_queue_edit_keeps_single_in_flight_submission_stop() {
    let mut f = Fixture::start().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let mut relay = OrderedRelay::connect(&mut f).await;
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","text":"busy-turn"}),
            )
            .await,
    );
    let busy_call = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;

    f.queue_behind_compaction("main").await;
    let req = f.send("original-queued").await;
    let (submit, send_submit) = relay.next("session.submit").await;
    send_submit.send(()).unwrap();
    let submit_reply = relay.response_for(&submit["id"]).await;
    let input_id = submit_reply["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.peer.ok("session/list", json!({})).await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":req}))
        .await;
    let (stop, send_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    let updated = other
        .rpc(
            "session.input.update",
            json!({
                "sessionId":f.id,"branchId":"main","inputId":input_id,
                "user":{"content":[{"type":"text","text":"edited-queued"}]}
            }),
        )
        .await;
    assert_eq!(updated["result"]["status"], "updated", "{updated}");
    f.peer.ok("session/list", json!({})).await;
    assert!(
        relay.calls.try_recv().is_err(),
        "queue edit must not send a second in-flight stop"
    );
    send_stop.send(()).unwrap();
    let stop_reply = relay.response_for(&stop["id"]).await;
    assert_eq!(stop_reply["result"]["outcome"], "withdrawn", "{stop_reply}");
    assert_eq!(f.peer.reply(req).await["error"]["code"], -32800);
    busy_call.send(Ok(())).expect("other turn stays running");
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_queued_cancel_during_reconnect_stops_consumed_opener() {
    let mut f = Fixture::start().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let dir = private_temp_dir("acp-lookup-reconnect-two-");
    let endpoint = dir.path().join("relay");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server_path = f.server.unix_path.clone().unwrap();
    let (cut_tx, mut cut_rx) = oneshot::channel::<()>();
    let (held_tx, mut held_rx) = mpsc::unbounded_channel::<(Value, oneshot::Sender<()>)>();
    let forward = tokio::spawn(async move {
        for round in 0..2 {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut native = UnixStream::connect(&server_path).await.unwrap();
            let (read, mut replies) = client.split();
            let (responses_in, mut write) = native.split();
            let (to_upstream, mut upstream_rx) = mpsc::unbounded_channel::<String>();
            let held_tx = held_tx.clone();
            let requests = async {
                let mut lines = BufReader::new(read).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if round == 1
                        && matches!(
                            frame["method"].as_str(),
                            Some("session.input_lookup" | "session.stop")
                        )
                    {
                        let (resume, wait) = oneshot::channel();
                        held_tx.send((frame, resume)).unwrap();
                        let to_upstream = to_upstream.clone();
                        tokio::spawn(async move {
                            if wait.await.is_ok() {
                                let _ = to_upstream.send(line);
                            }
                        });
                    } else {
                        let _ = to_upstream.send(line);
                    }
                }
            };
            let writer = async {
                while let Some(line) = upstream_rx.recv().await {
                    if write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let downstream = async {
                let mut lines = BufReader::new(responses_in).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    if replies
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            if round == 0 {
                tokio::select! {
                    _ = &mut cut_rx => {},
                    _ = requests => {},
                    _ = writer => {},
                    _ = downstream => {},
                }
            } else {
                tokio::select! {
                    _ = requests => {},
                    _ = writer => {},
                    _ = downstream => {},
                }
            }
        }
    });
    let mut peer = Peer::connect_to(endpoint, None).await;
    peer.initialize().await;
    std::mem::swap(&mut f.peer, &mut peer);
    peer.finish().await;
    f.attach().await;
    f.peer.updates.clear();

    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","text":"first-turn"}),
            )
            .await,
    );
    let first_call = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.queue_behind_compaction("main").await;
    let queued_req = f.send("queued-b").await;
    let trailing = f.send("queued-c").await;
    let ids = f.inputs("main", 2).await;
    let barrier = f.send("/usage help").await;
    f.peer.accepted(barrier).await;
    let session = f.session();
    let mut sids = Vec::new();
    for e in branch_events(&session, "main", ..).await.unwrap() {
        if let EventKind::InputMessage(d) = &e.kind
            && ids.contains(&e.id)
        {
            sids.push(d.submission_id.clone().unwrap());
        }
    }
    assert_eq!(sids.len(), 2);
    cut_tx.send(()).unwrap();
    let mut held = Vec::new();
    for _ in 0..2 {
        let (lookup, release) = settled("reconnect lookup held", held_rx.recv())
            .await
            .unwrap();
        assert_eq!(lookup["method"], "session.input_lookup", "{lookup}");
        assert!(
            sids.iter()
                .any(|id| lookup["params"]["submissionId"] == *id)
        );
        held.push(release);
    }
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    first_call.send(Ok(())).unwrap();
    let mut second_call = f.call().await;
    let opened = f.peer.accepted(queued_req).await;
    assert_eq!(opened, ids[0]);
    f.peer.ok("session/list", json!({})).await;
    assert!(
        branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == opened))
    );
    for release in held {
        release.send(()).unwrap();
    }
    let mut stops = Vec::new();
    for _ in 0..3 {
        let (frame, release) = settled("reconnect stop", held_rx.recv()).await.unwrap();
        assert_eq!(frame["method"], "session.stop", "{frame}");
        stops.push(frame["params"].clone());
        release.send(()).unwrap();
        if stops.iter().any(|s| s["submissionId"] == sids[0])
            && stops.iter().any(|s| s["submissionId"] == sids[1])
        {
            break;
        }
    }
    assert_eq!(f.peer.reply(trailing).await["error"]["code"], -32800);
    assert!(
        stops
            .iter()
            .any(|s| s == &json!({"sessionId":f.id,"submissionId":sids[1]})),
        "{stops:?}"
    );
    assert!(
        stops
            .iter()
            .any(|s| s == &json!({"sessionId":f.id,"submissionId":sids[0]})),
        "{stops:?}"
    );
    settled("cancelled B", second_call.closed()).await;
    f.peer.wait_update(|u| u["messageId"] == opened).await;
    let previous = f
        .peer
        .updates
        .iter()
        .take_while(|u| u["messageId"] != opened)
        .filter(|u| u.get("stopReason").is_some())
        .count();
    f.peer.ended(previous + 1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_switch_reuses_the_unwritten_key_on_the_new_branch() {
    let mut f = Fixture::start().await;
    let session = f.session();
    let mut native = Client::new_version(&f.server, false, 3).await;
    f.model.1.store(false, Ordering::SeqCst);
    let branch = json!({
        "sessionId":f.id,
        "parentBranchId":"main",
        "at":session.sequence("main").unwrap(),
        "prompt":"branch"
    });
    let result = native.rpc("session.branch_create", branch).await;
    assert_ok(&result);
    let child = result["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let mut relay = OrderedRelay::connect(&mut f).await;

    let first = f.send("redirect-key").await;
    let (old, send_old) = relay.next("session.submit").await;
    assert_eq!(old["params"]["branchId"], "main");
    f.peer
        .notify("$/cancel_request", json!({"requestId":first}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":child}),
            )
            .await,
    );
    send_old.send(()).unwrap();
    let rejected = relay.response_for(&old["id"]).await;
    assert_eq!(
        rejected["error"]["data"]["appError"], "branch_not_default",
        "{rejected}"
    );
    assert_eq!(f.peer.reply(first).await["error"]["code"], -32800);

    let stale = f.send("redirect-key").await;
    f.changed(stale).await;
    f.reload().await;
    let again = f.send("redirect-key").await;
    let (new, send_new) = relay.next("session.submit").await;
    assert_eq!(new["params"]["branchId"], child);
    assert_eq!(new["params"]["submissionId"], old["params"]["submissionId"]);
    send_new.send(()).unwrap();
    let mid = f.peer.accepted(again).await;
    let call = f.call().await;
    assert!(relay.calls.try_recv().is_err());
    call.send(Ok(())).expect("resend turn stays running");
    f.peer.ended_after_message(&mid).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_stop_retries_after_reconnect_lookup_error_and_cancels_the_model() {
    let mut f = Fixture::start().await;
    let mut observer = Client::new_version(&f.server, false, 3).await;
    assert_ok(
        &observer
            .rpc("session.attach", json!({"sessionId":f.id}))
            .await,
    );
    let dir = private_temp_dir("acp-lost-stop-");
    let endpoint = dir.path().join("relay");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let path = f.server.unix_path.clone().unwrap();
    let forward = tokio::spawn(async move {
        let mut sid = Value::Null;
        let mut stops = Vec::new();
        let mut failed = false;
        for reconnected in [false, true] {
            let (socket, _) = listener.accept().await.unwrap();
            let upstream = UnixStream::connect(&path).await.unwrap();
            let (read, mut write) = upstream.into_split();
            let (requests, mut replies) = socket.into_split();
            let mut requests = BufReader::new(requests).lines();
            let mut responses = BufReader::new(read).lines();
            loop {
                tokio::select! {
                    request = requests.next_line() => {
                        let Ok(Some(line)) = request else { break };
                        let frame: Value = serde_json::from_str(&line).unwrap();
                        match frame["method"].as_str() {
                            Some("session.submit") => {
                                assert!(sid.is_null());
                                sid = frame["params"]["submissionId"].clone();
                                assert!(sid.is_string());
                            }
                            Some("session.stop") => {
                                assert_eq!(frame["params"]["submissionId"], sid);
                                stops.push(reconnected);
                                if !reconnected {
                                    break;
                                }
                                assert!(failed);
                            }
                            Some("session.input_lookup") if reconnected && !failed => {
                                assert_eq!(frame["params"]["submissionId"], sid);
                                failed = true;
                                let error = json!({
                                    "jsonrpc":"2.0", "id":frame["id"],
                                    "error":{"code":-32000,"message":"reloading",
                                        "data":{"appError":"service_reloading"}}
                                });
                                replies.write_all(format!("{error}\n").as_bytes()).await.unwrap();
                                continue;
                            }
                            _ => {}
                        }
                        write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
                    }
                    response = responses.next_line() => {
                        let Ok(Some(line)) = response else { break };
                        if !reconnected && sid.is_string() {
                            continue;
                        }
                        if replies.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
        (sid, stops)
    });
    let mut peer = Peer::connect_to(endpoint, None).await;
    peer.initialize().await;
    std::mem::swap(&mut f.peer, &mut peer);
    peer.finish().await;
    f.attach().await;
    f.peer.updates.clear();
    let req = f
        .peer
        .send(
            "session/prompt",
            json!({"sessionId":f.id,"prompt":[{"type":"text","text":"lost-stop"}]}),
        )
        .await;
    let mut call = f.call().await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":req}))
        .await;
    let reply = f.peer.reply(req).await;
    assert_eq!(reply["error"]["data"]["code"], "submission_unknown");
    tokio::time::timeout(Duration::from_secs(30), call.closed())
        .await
        .expect("the retried stop must cancel the model call");
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.finish().await;
    let (sid, stops) = tokio::time::timeout(Duration::from_secs(30), forward)
        .await
        .expect("relay shutdown")
        .unwrap();
    assert_eq!(reply["error"]["data"]["submissionId"], sid);
    assert_eq!(stops, [false, true]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ownership_retries_a_lost_stop_only_on_the_original_turn() {
    for successor in [false, true] {
        let mut f = Fixture::start().await;
        let mut native = Client::new_version(&f.server, false, 3).await;
        assert_ok(
            &native
                .rpc("session.attach", json!({"sessionId":f.id}))
                .await,
        );
        let mut relay = Relay::connect(&mut f).await;
        let mut call = f.hold().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        let session = f.session();
        let turn = session.state("main").unwrap().turn_id.unwrap();
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
        let (params, _withheld) = relay.next("session.stop").await;
        assert_eq!(params["turnId"], turn);
        relay.forward.abort();
        assert!(relay.forward.await.unwrap_err().is_cancelled());
        f.peer.updates.clear();
        if successor {
            call.send(Ok(())).unwrap();
            session.idle("main").await.unwrap();
            assert_ok(&native.rpc("session.submit", json!({"sessionId":f.id,"branchId":"main","text":"other","submissionId":uuid::Uuid::new_v4().to_string()})).await);
            call = f.call().await;
        }
        let switched = next_switch(&f.id);
        let mut relay = Relay::listen(&f.server, relay._dir, relay.listener, false);
        switched.await;
        let next = f.send("queued after reconnect").await;
        let mid = if successor {
            let mid = f.peer.accepted(next).await;
            assert_eq!(f.inputs("main", 3).await[2], mid);
            assert!(relay.calls.try_recv().is_err());
            call.send(Ok(())).expect("other client's turn stayed live");
            mid
        } else {
            let (retry, release) = relay.next("session.stop").await;
            assert_eq!(retry, params);
            release.send(()).unwrap();
            settled("original turn stopped", call.closed()).await;
            f.peer.accepted(next).await
        };
        f.call().await.send(Ok(())).unwrap();
        f.peer.ended_after_message(&mid).await;
        let reasons: Vec<_> = f
            .peer
            .updates
            .iter()
            .filter_map(|u| u["stopReason"].as_str())
            .collect();
        if successor {
            assert_eq!(reasons, ["end_turn", "end_turn"]);
        } else {
            assert_eq!(reasons, ["cancelled", "end_turn"]);
        }
        assert!(relay.calls.try_recv().is_err());
        drop(native);
        f.finish().await;
        relay.forward.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ownership_cancel_during_catch_up_uses_the_latest_received_turn() {
    for after in [false, true] {
        let mut f = Fixture::start().await;
        let mut native = Client::new_version(&f.server, false, 3).await;
        assert_ok(
            &native
                .rpc("session.attach", json!({"sessionId":f.id}))
                .await,
        );
        let relay = Relay::connect(&mut f).await;
        let first = f.hold().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        let session = f.session();
        let a = session.state("main").unwrap().turn_id.unwrap();
        let (reading, resume) = dim_acp::lookup_gate::install(format!("snapshot:{}", f.id));
        relay.forward.abort();
        assert!(relay.forward.await.unwrap_err().is_cancelled());
        let mut relay = Relay::listen(&f.server, relay._dir, relay.listener, false);
        settled("catch-up history", reading).await.unwrap();
        if !after {
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
            f.peer.ok("session/list", json!({})).await;
        }
        first.send(Ok(())).unwrap();
        session.idle("main").await.unwrap();
        let (held, release) = dim_acp::lookup_gate::install(format!("held-start:{}", f.id));
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":f.id,"branchId":"main","text":"second"}),
                )
                .await,
        );
        let mut second = f.call().await;
        let b = session.state("main").unwrap().turn_id.unwrap();
        settled("second turn held", held).await.unwrap();
        release.send(()).unwrap();
        if after {
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
            f.peer.ok("session/list", json!({})).await;
        }
        resume.send(()).unwrap();
        let (stop, send) = relay.next("session.stop").await;
        assert_eq!(stop["turnId"], if after { b } else { a });
        send.send(()).unwrap();
        if after {
            settled("second turn stopped", second.closed()).await;
        } else {
            second
                .send(Ok(()))
                .expect("earlier cancel spared the second turn");
        }
        f.peer.ended(2).await;
        assert_eq!(
            f.peer.updates.last().unwrap()["stopReason"],
            if after { "cancelled" } else { "end_turn" }
        );
        f.finish().await;
        relay.forward.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_target_stops_released_input_before_model_invocation() {
    let mut f = Fixture::start().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut start =
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/start");
    let mut preparation =
        dim_agent_capabilities::prompt::testing::hold_first_preparation(&f.id, "main");
    let request = f.send("prestart").await;
    let (submit, release) = relay.next("session.submit").await;
    release.send(()).unwrap();
    assert!(!f.peer.accepted(request).await.is_empty());
    settled("turn start held", start.arrived()).await;
    relay.forward.abort();
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    start.release();
    settled("before model invocation", preparation.arrived()).await;

    let (reading, resume) = dim_acp::lookup_gate::install(format!("snapshot:{}", f.id));
    let mut relay = OrderedRelay::listen(&f, relay._dir, relay.listener);
    settled("catch-up history", reading).await.unwrap();
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    resume.send(()).unwrap();
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.peer.ok("session/list", json!({})).await;
    let (stop, send) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":f.id,"submissionId":submit["params"]["submissionId"]})
    );
    send.send(()).unwrap();
    let result = relay.response_for(&stop["id"]).await;
    assert_eq!(result["result"]["outcome"], "turnStopped", "{result}");
    preparation.release();
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    f.session().idle("main").await.unwrap();
    assert!(f.calls.try_recv().is_err());
    assert!(relay.calls.try_recv().is_err());
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_retries_the_original_turn_after_the_default_changes_offline() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId":f.id}))
            .await,
    );
    let session = f.session();
    f.model.1.store(false, Ordering::SeqCst);
    let created = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":f.id,"parentBranchId":"main",
                "at":session.sequence("main").unwrap(),"prompt":"branch"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);

    let mut relay = Relay::connect(&mut f).await;
    let mut original = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let turn = session.state("main").unwrap().turn_id.unwrap();
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let (params, _withheld) = relay.next("session.stop").await;
    assert_eq!(params["branchId"], "main");
    assert_eq!(params["turnId"], turn);
    relay.forward.abort();
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    f.peer.updates.clear();
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":child}),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":child,"text":"independent"}),
            )
            .await,
    );
    let other = f.call().await;
    assert_eq!(session.state("main").unwrap().turn_id.as_ref(), Some(&turn));
    let mut relay = Relay::listen(&f.server, relay._dir, relay.listener, false);
    f.peer
        .wait_update(|u| {
            u["sessionUpdate"] == "notice"
                && u["severity"] == "warning"
                && u["title"].as_str().unwrap().contains("Reload this session")
        })
        .await;
    let (retry, release) = relay.next("session.stop").await;
    assert_eq!(retry, params);
    release.send(()).unwrap();
    settled("original turn stopped", original.closed()).await;
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(end) if end.turn_id == turn
            && matches!(end.outcome, dim_agent_types::TurnOutcome::Cancelled { .. })
    )));
    other.send(Ok(())).expect("child turn stayed live");
    f.peer.wait_update(|u| u["stopReason"] == "end_turn").await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_switch_only_stops_the_selected_turn() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    let session = f.session();
    let id = f.id.clone();
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    f.model.1.store(false, Ordering::SeqCst);
    let created = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main",
                "at":session.sequence("main").unwrap(),"prompt":"branch"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let mut relay = Relay::connect(&mut f).await;
    let submit = |branch: &str| json!({"sessionId":id,"branchId":branch,"text":"independent"});
    assert_ok(&native.rpc("session.submit", submit("main")).await);
    let original = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let a = session.state("main").unwrap().turn_id.unwrap();

    let (reading, resume) = dim_acp::lookup_gate::install(format!("snapshot:{id}"));
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    settled("child snapshot", reading).await.unwrap();
    let (held, release) = dim_acp::lookup_gate::install(format!("held-start:{id}"));
    assert_ok(&native.rpc("session.submit", submit(child)).await);
    let mut selected = f.call().await;
    let b = session.state(child).unwrap().turn_id.unwrap();
    settled("child turn received", held).await.unwrap();
    release.send(()).unwrap();
    f.peer
        .notify("session/cancel", json!({"sessionId":id}))
        .await;
    let (stop, send) = relay.next("session.stop").await;
    assert_eq!(stop, json!({"sessionId":id,"branchId":child,"turnId":b}));
    send.send(()).unwrap();
    tokio::select! {
        extra = relay.calls.recv() => panic!("unexpected request: {extra:?}"),
        () = settled("child stopped", selected.closed()) => {}
    }
    session.idle(child).await.unwrap();
    original.send(Ok(())).expect("original turn stayed live");
    session.idle("main").await.unwrap();
    resume.send(()).unwrap();
    tokio::select! {
        extra = relay.calls.recv() => panic!("unexpected request: {extra:?}"),
        _ = async {
            f.peer.wait_update(|u| u["stopReason"] == "cancelled").await;
            f.peer.ok("session/list", json!({})).await
        } => {}
    }
    assert!(relay.calls.try_recv().is_err());
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(end) if end.turn_id == a
            && matches!(&end.outcome, dim_agent_types::TurnOutcome::Completed { reason } if reason == "end_turn")
    )));
    let events = branch_events(&session, child, ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(end) if end.turn_id == b
            && matches!(end.outcome, dim_agent_types::TurnOutcome::Cancelled { .. })
    )));
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_across_turn_end_uses_the_turn_visible_when_submitting() {
    for during_lookup in [false, true] {
        let mut f = Fixture::start().await;
        let first = f.hold().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        let mut relay = OrderedRelay::connect(&mut f).await;
        let pause = during_lookup.then(|| dim_acp::lookup_gate::install(f.id.clone()));
        let next = f.send("next").await;
        let call = if let Some((paused, release)) = pause {
            settled("lookup", paused).await.unwrap();
            first.send(Ok(())).unwrap();
            f.peer.ended(1).await;
            release.send(()).unwrap();
            relay.next("session.submit").await
        } else {
            let call = relay.next("session.submit").await;
            first.send(Ok(())).unwrap();
            f.peer.ended(1).await;
            call
        };
        assert_eq!(
            call.0["params"]["mode"],
            if during_lookup { "queue" } else { "steer" }
        );
        call.1.send(()).unwrap();
        let mid = f.peer.accepted(next).await;
        f.call().await.send(Ok(())).unwrap();
        f.peer.ended(2).await;
        assert_eq!(f.peer.states(), ["idle", "running", "idle"]);
        assert_eq!(
            f.peer
                .updates
                .iter()
                .filter(|u| u["messageId"] == mid)
                .count(),
            1
        );
        assert_eq!(f.inputs("main", 2).await.len(), 2);
        f.finish().await;
        relay.forward.await.unwrap();
    }
}

async fn wait_for_queued_turn(peer: &mut Peer, message: &str) {
    loop {
        let mut replied = false;
        for update in peer
            .updates
            .iter()
            .skip_while(|u| u["messageId"] != message)
        {
            replied |= update["sessionUpdate"] == "agent_message_chunk";
            if let Some(reason) = update.get("stopReason") {
                assert_eq!(update["state"], "idle");
                assert_eq!(reason, "end_turn");
                if replied {
                    return;
                }
            }
        }
        let frame = peer.read().await;
        peer.update(frame);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steering_does_not_overtake_a_pipelined_manual_compaction() {
    let (mut f, mut relay, other, gate) = before_compaction().await;
    drop(other);
    f.model.1.store(true, Ordering::SeqCst);
    let opening = f.send("first").await;
    relay.next("session.submit").await.1.send(()).unwrap();
    f.peer.accepted(opening).await;
    let call = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let (paused, release) = dim_acp::lookup_gate::install(format!("compact:{}", f.id));
    let compact = f.send("/compact").await;
    let next = f.send("after").await;
    f.peer.accepted(compact).await;
    settled("compact dispatch", paused).await.unwrap();
    f.peer.ok("session/list", json!({})).await;
    release.send(()).unwrap();
    let (submit, forward) = relay.next("session.submit").await;
    assert_eq!(submit["params"]["mode"], "queue");
    assert!(
        branch_events(&f.session(), "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::ContextCompact(_)))
    );
    forward.send(()).unwrap();
    let ids = f.inputs("main", 5).await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    let submitted = events.iter().find(|e| e.id == ids[4]).unwrap();
    assert!(matches!(&submitted.kind,EventKind::InputMessage(data)
        if data.effective_mode()==dim_agent_types::InputMode::Queue));
    call.send(Ok(())).unwrap();
    settled("manual compaction", gate.ready.notified()).await;
    gate.proceed.notify_one();
    assert_eq!(f.peer.accepted(next).await, ids[4]);
    f.call().await.send(Ok(())).unwrap();
    wait_for_queued_turn(&mut f.peer, &ids[4]).await;
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_prompt_queues_before_manual_compaction_is_sent() {
    let (mut f, mut relay, other, gate) = before_compaction().await;
    drop(other);
    let (paused, release) = dim_acp::lookup_gate::install(format!("compact:{}", f.id));
    let compact = f.send("/compact").await;
    f.peer.accepted(compact).await;
    settled("compact dispatch", paused).await.unwrap();
    let next = f.send("during").await;
    let (submit, forward) = relay.next("session.submit").await;
    assert_eq!(submit["params"]["mode"], "queue");
    release.send(()).unwrap();
    settled("manual compaction", gate.ready.notified()).await;
    forward.send(()).unwrap();
    let ids = f.inputs("main", 4).await;
    let (result, deliver) = dim_acp::lookup_gate::install(format!("slash-result:{}", f.id));
    let (reply, resume) = dim_acp::lookup_gate::install(format!("command-reply:{}", f.id));
    let mut start =
        dim_app_server::storage::timeline_testing::hold_publication(&f.id, "main", "turn/start");
    gate.proceed.notify_one();
    assert_eq!(f.peer.accepted(next).await, ids[3]);
    f.peer.wait_update(|u| u["messageId"] == ids[3]).await;
    settled("queued turn start", start.arrived()).await;
    settled("compact result", result).await.unwrap();
    deliver.send(()).unwrap();
    settled("compact reply", reply).await.unwrap();
    resume.send(()).unwrap();
    start.release();
    wait_for_queued_turn(&mut f.peer, &ids[3]).await;
    assert!(f.peer.states().ends_with(&["idle", "running", "idle"]));
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_v1_withdraws_before_stopping_the_inherited_turn() {
    for consumed in [false, true] {
        let mut f = Fixture::start().await;
        let first = f.hold().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        f.peer.finish().await;
        settled("previous connection detached", async {
            while f.server.uses(&f.id) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let (mut peer, mut relay) = Relay::uninitialized(&f.server, false).await;
        peer.ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
        peer.ok(
            "session/resume",
            json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
        )
        .await;
        f.peer = peer;
        let prompt = f
            .peer
            .send(
                "session/prompt",
                json!({
                    "sessionId":f.id,"prompt":[{"type":"text","text":"queued"}]
                }),
            )
            .await;
        let queued = f.inputs("main", 2).await.pop().unwrap();
        let session = f.session();
        let events = branch_events(&session, "main", ..).await.unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == queued))
        );
        let archive = f
            .peer
            .send("session/archive", json!({"sessionId":f.id}))
            .await;
        let (target, release) = relay.next("session.input.withdraw").await;
        assert_eq!(
            target,
            json!({"sessionId":f.id,"branchId":"main","inputId":queued})
        );
        let mut running = if consumed {
            first.send(Ok(())).unwrap();
            f.call().await
        } else {
            first
        };
        release.send(()).unwrap();
        let (branch, release) = relay.next("session.stop").await;
        assert!(branch.get("submissionId").is_none());
        let events = branch_events(&session, "main", ..).await.unwrap();
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputDeleted(d) if d.input_id == queued)),
            !consumed
        );
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == queued)),
            consumed
        );
        if !consumed {
            assert!(!running.is_closed());
        }
        release.send(()).unwrap();
        assert_eq!(
            f.peer.reply(prompt).await["result"]["stopReason"],
            "cancelled"
        );
        assert_eq!(f.peer.reply(archive).await["result"], json!({}));
        settled("running turn stopped", running.closed()).await;
        assert!(f.calls.try_recv().is_err());
        f.finish().await;
        relay.forward.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_allows_a_client_attaching_after_the_check_to_keep_working() {
    let mut f = Fixture::start().await;
    let mut relay = Relay::connect(&mut f).await;
    let mut first = f.hold().await;
    let session = json!({"sessionId":f.id});
    let archive = f.peer.send("session/archive", session.clone()).await;
    let (_, release) = relay.next("session.stop").await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", session).await);
    release.send(()).unwrap();
    assert_eq!(f.peer.reply(archive).await["result"], json!({}));
    settled("original turn stopped", first.closed()).await;
    f.model.1.store(false, Ordering::SeqCst);
    crate::deletion::turn(&mut other, &f.id, "still working").await;
    let list = f.peer.ok("session/list", json!({"archived":"only"})).await;
    assert_eq!(list["sessions"][0]["sessionId"], f.id);
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_preserves_messages_left_by_a_detached_client() {
    use dim_agent_types::TurnOutcome;
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let session = f.session();
    let before = session.sequence("main").unwrap();
    let mut other = Client::new_version(&f.server, false, 3).await;
    let target = json!({"sessionId":f.id});
    assert_ok(&other.rpc("session.attach", target.clone()).await);
    let mut queued = Vec::new();
    for text in ["second", "third"] {
        let submit = other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","mode":"queue","text":text}),
            )
            .await;
        assert_ok(&submit);
        queued.push(submit["result"]["event"]["id"].as_str().unwrap().to_owned());
    }
    assert_ok(&other.rpc("session.detach", target).await);
    drop(other);
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    settled("original call stopped", first.closed()).await;
    for _ in &queued {
        f.call().await.send(Ok(())).expect("queued turn stopped");
    }
    let reply = f.peer.reply(close).await;
    assert_eq!(reply["result"], json!({}), "{reply}");
    let events = branch_events(&session, "main", ..).await.unwrap();
    let mut consumed = Vec::new();
    let mut outcomes = Vec::new();
    let mut stops = 0;
    for event in events.iter().filter(|e| e.sequence > before) {
        match &event.kind {
            EventKind::InputConsumed(d) if queued.contains(&d.input_id) => {
                consumed.push(d.input_id.clone())
            }
            EventKind::InputDeleted(_) => panic!("close deleted queued input"),
            EventKind::StopInterrupt(_) => stops += 1,
            EventKind::TurnEnd(d) => outcomes.push(&d.outcome),
            _ => {}
        }
    }
    assert_eq!(stops, 1);
    assert_eq!(consumed, queued);
    assert!(
        matches!(
            outcomes.as_slice(),
            [
                TurnOutcome::Cancelled { .. },
                TurnOutcome::Completed { .. },
                TurnOutcome::Completed { .. }
            ]
        ),
        "{outcomes:?}"
    );
    f.finish().await;
}

async fn delegate_wait(client: &mut Client, cwd: &std::path::Path) -> (String, Value) {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": cwd, "tools": ["echo","hold","agent"],
                "permissionPolicy":{"allowedTools":["echo","hold","agent"]}
            }),
        )
        .await;
    assert_ok(&created);
    let lead = created["result"]["sessionId"].as_str().unwrap();
    let agents = client.rpc("agent.list", json!({})).await;
    let request = json!({
        "action":"request","agentId":agents["result"][0]["agentId"],
        "prompt":r#"tool:hold {}"#
    });
    crate::deletion::turn(client, lead, &format!("tool:agent {request}")).await;
    let parent = json!({"sessionId":lead,"branchId":"main"});
    let pending = client.rpc("session.collaboration.pending", parent).await;
    assert_ok(&pending);
    (lead.to_owned(), pending["result"]["requests"][0].clone())
}

async fn waiting_member(
    dispatch: &crate::model_get::HeldDispatch,
) -> (
    Fixture,
    Session,
    Value,
    Arc<crate::collaboration::GateTools>,
) {
    let store = crate::deletion::Store::new();
    let (tx, calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(false)));
    let tools = Arc::new(crate::collaboration::GateTools::new(Arc::new(
        tokio::sync::Semaphore::new(0),
    )));
    let mut config = store.config();
    config
        .session_defaults
        .tools
        .get_or_insert_default()
        .push("hold".into());
    let server = launch_inner_with_model(
        tools.clone(),
        Some(model.clone()),
        config,
        dim_app_server::collaboration::install,
        |builder| dispatch.install(builder),
    )
    .await
    .unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let (lead, delegation) = delegate_wait(&mut client, &store.0).await;
    let member = delegation["delivery"]["session_id"].as_str().unwrap();
    let child = agent.get_session(member).unwrap();
    settled("delivered member waiting", tools.started()).await;
    drop(client);
    settled("creator detached", async {
        while server.uses(&lead) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    let mut f = Fixture {
        store,
        model,
        calls,
        server,
        peer,
        id: lead,
    };
    f.attach().await;
    f.session().idle("main").await.unwrap();
    (f, child, delegation, tools)
}

async fn cancel_member(f: &Fixture, child: &Session, append_for: Option<&str>, busy: bool) {
    let mut client = Client::new_version(&f.server, false, 3).await;
    let mut params = json!({"sessionId":f.id,"branchId":"main","memberSessionId":child.id()});
    if let Some(id) = append_for {
        params["appendReportFor"] = json!(id);
    }
    if busy {
        f.server
            .service::<dim_app_server::storage::SessionStore>()
            .unwrap()
            .timeline_diagnostics()
            .fail_query_at(
                child.sequence("main").unwrap(),
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    None,
                ),
            );
    }
    let reply = client.rpc("session.collaboration.cancel", params).await;
    let interrupted = crate::collaboration::committed_has(
        child.line("main").unwrap().timeline(),
        "stop/interrupt",
    )
    .await;
    if busy {
        assert_eq!(reply["error"]["code"], -32603, "{reply}");
        assert!(!interrupted);
    } else {
        assert_eq!(reply["result"]["status"], "cancelled", "{reply}");
        assert!(interrupted);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_scoped_cancel_preserves_completed_report() {
    failed_scoped_cancel(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_scoped_cancel_preserves_ordinary_cancel_report() {
    failed_scoped_cancel(true).await;
}

async fn failed_scoped_cancel(cancel: bool) {
    use crate::collaboration::{fact, report};
    use dim_agent_types::{CollaborationOutcome, InputMode};
    let mut dispatch = crate::model_get::HeldDispatch::new();
    let (mut f, child, delegation, tools) = waiting_member(&dispatch).await;
    let session = f.session();
    let before = session.sequence("main").unwrap();
    let request = delegation["eventId"].as_str().unwrap();
    dispatch
        .pause(child.line("main").unwrap().timeline(), "main")
        .await;
    cancel_member(&f, &child, Some(request), true).await;
    if cancel {
        cancel_member(&f, &child, None, false).await;
    } else {
        tools.add_permits(1);
    }
    dispatch.release();
    fact(&session, "member report", |events| {
        let result = events.iter().find_map(|e| match &e.kind {
            EventKind::CollaborationResult(d) if d.request_event_id == request => {
                assert!(matches!(
                    (&d.outcome, cancel),
                    (CollaborationOutcome::Completed, false)
                        | (CollaborationOutcome::Cancelled { .. }, true)
                ));
                Some(&e.id)
            }
            _ => None,
        })?;
        events.iter().find_map(|e| match &e.kind {
            EventKind::InputMessage(d) if report(d) == Some(result) => {
                assert_eq!(d.mode, Some(InputMode::Steer));
                Some(())
            }
            _ => None,
        })
    })
    .await;
    fact(&session, "parent turn ended", |events| {
        events
            .iter()
            .any(|e| e.sequence > before && matches!(e.kind, EventKind::TurnEnd(_)))
            .then_some(())
    })
    .await;
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let after = events.iter().filter(|e| e.sequence > before);
    assert_eq!(
        after
            .clone()
            .filter(|e| matches!(e.kind, EventKind::TurnStart(_)))
            .count(),
        1
    );
    assert_eq!(
        after
            .filter(|e| matches!(e.kind, EventKind::ModelCall(_)))
            .count(),
        1
    );
    f.peer.ok("session/close", json!({"sessionId": f.id})).await;
    f.finish().await;
}

enum ReportTiming {
    BeforeIdle,
    AfterDetach,
    AfterFailedCancel,
    DuringCancel,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_appends_member_report_after_failed_cancel() {
    close_member_report(ReportTiming::AfterFailedCancel).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_appends_member_report_during_cancel() {
    close_member_report(ReportTiming::DuringCancel).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_appends_member_report_before_final_idle() {
    close_member_report(ReportTiming::BeforeIdle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_appends_member_report_after_detach() {
    close_member_report(ReportTiming::AfterDetach).await;
}

async fn close_member_report(timing: ReportTiming) {
    use crate::collaboration::{committed_has, fact, report};
    use dim_agent_types::{CollaborationOutcome, InputMode};
    let mut dispatch = crate::model_get::HeldDispatch::new();
    let (mut f, child, delegation, _tools) = waiting_member(&dispatch).await;
    f.model.1.store(true, Ordering::SeqCst);
    let late = !matches!(timing, ReportTiming::BeforeIdle);
    let session = f.session();
    let before = session.sequence("main").unwrap();
    let request = delegation["eventId"].as_str().unwrap();
    let adopt = f
        .server
        .service::<dim_app_server::collaboration::Collaboration>()
        .unwrap()
        .hold_next_adopt_write();
    let pause = if late {
        dispatch
            .pause(child.line("main").unwrap().timeline(), "main")
            .await;
        match timing {
            ReportTiming::AfterFailedCancel => cancel_member(&f, &child, None, true).await,
            ReportTiming::DuringCancel => cancel_member(&f, &child, None, false).await,
            _ => {}
        }
        None
    } else {
        Some(dim_acp::lookup_gate::install(format!(
            "members-cancelled:{}",
            f.id
        )))
    };
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    if late {
        let frame = f.peer.reply(close).await;
        assert_eq!(frame["result"], json!({}), "{frame}");
        assert_eq!(f.server.uses(&f.id), 0);
        assert!(committed_has(child.line("main").unwrap().timeline(), "stop/interrupt").await);
        assert!(
            !committed_has(
                session.line("main").unwrap().timeline(),
                "collaboration/result"
            )
            .await
        );
        dispatch.release();
    }
    let (held, release) = settled("report ready", adopt).await.unwrap();
    assert_eq!(held, f.id);
    assert!(
        branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| e.sequence > before && matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    let resume = if let Some((paused, resume)) = pause {
        settled("cancel answered", paused).await.unwrap();
        Some(resume)
    } else {
        None
    };
    release.send(()).unwrap();
    let (result, input, applied) = fact(&session, "report applied", |events| {
        let result = events.iter().find(|e| {
            matches!(&e.kind, EventKind::CollaborationResult(d) if d.request_event_id == request)
        })?;
        let input = events.iter().find(
            |e| matches!(&e.kind, EventKind::InputMessage(d) if report(d) == Some(&result.id)),
        )?;
        let applied = events
            .iter()
            .find(|e| matches!(&e.kind, EventKind::InputApplied(d) if d.input_id == input.id))?;
        Some((result.id.clone(), input.id.clone(), applied.sequence))
    })
    .await;
    let mut progress = session.dispatch_watch("main").unwrap();
    settled(
        "report dispatched",
        progress.wait_for(|d| d.sequence >= applied),
    )
    .await
    .unwrap();
    tokio::select! {
        call = f.calls.recv() => {
            let call = call.unwrap();
            assert!(!call.is_closed());
            let events = branch_events(&session, "main", ..).await.unwrap();
            let turns = events.iter().filter(|e| {
                e.sequence > before && matches!(e.kind, EventKind::TurnStart(_))
            }).count();
            panic!("cancellation report started {turns} extra parent turn(s) and a model call");
        }
        idle = session.idle("main") => { idle.unwrap(); },
    }
    if let Some(resume) = resume {
        resume.send(()).unwrap();
        let frame = f.peer.reply(close).await;
        assert_eq!(frame["result"], json!({}), "{frame}");
    }
    assert_eq!(f.server.uses(&f.id), 0);
    child.idle("main").await.unwrap();
    assert!(!child.state("main").unwrap().running);
    for reopen in [false, true] {
        if reopen {
            let list = f.peer.ok("session/list", json!({})).await;
            assert!(
                list["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["sessionId"] == f.id)
            );
            f.attach().await;
        }
        let events = branch_events(&f.session(), "main", ..).await.unwrap();
        let results: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::CollaborationResult(d) if d.request_event_id == request => {
                    Some((&e.id, &d.outcome))
                }
                _ => None,
            })
            .collect();
        assert!(matches!(
            results.as_slice(),
            [(id, CollaborationOutcome::Cancelled { .. })] if **id == result
        ));
        let reports: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::InputMessage(d) if report(d) == Some(&result) => Some((&e.id, d.mode)),
                _ => None,
            })
            .collect();
        assert_eq!(reports, [(&input, Some(InputMode::Append))]);
        assert!(!events.iter().any(|e| e.sequence > before
            && match &e.kind {
                EventKind::TurnStart(_) | EventKind::ModelStart(_) => true,
                EventKind::InputDeleted(d) => d.input_id == input,
                EventKind::InputConsumed(d) => d.input_id == input,
                _ => false,
            }));
        assert!(f.calls.try_recv().is_err());
    }
    let mut client = Client::new_version(&f.server, false, 3).await;
    let pending = client
        .rpc(
            "session.collaboration.pending",
            json!({"sessionId":f.id,"branchId":"main"}),
        )
        .await;
    assert_eq!(pending["result"]["requests"], json!([]), "{pending}");
    let prompt = f.send("continue").await;
    let message = f.peer.accepted(prompt).await;
    f.call().await.send(Ok(())).unwrap();
    f.peer.ended_after_message(&message).await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    let consumed: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::InputConsumed(d) if d.input_id == input || d.input_id == message => {
                Some(&d.input_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(consumed, [&input, &message]);
    let calls: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ModelCall(d) if e.sequence > before => Some(&d.request.messages),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        serde_json::to_string(calls[0])
            .unwrap()
            .matches(&result)
            .count(),
        1
    );
    drop(client);
    f.finish().await;
}

enum GoalWrite {
    V1Control,
    V1Slash,
    V2Control,
    V2Set,
    V2Resume,
    V2Cancel,
}

async fn archive_during_goal_write(write: GoalWrite) {
    let v2 = !matches!(write, GoalWrite::V1Control | GoalWrite::V1Slash);
    let cancel = matches!(write, GoalWrite::V2Cancel);
    let command = if matches!(write, GoalWrite::V2Resume) {
        "/goal resume"
    } else {
        "/goal set Reach orbit"
    };
    let (mut f, mut native) = goal_fixture().await;
    let (peer, mut relay) = Relay::uninitialized(&f.server, false).await;
    let held = if v2 {
        None
    } else {
        let first = f.hold().await;
        f.peer.wait_update(|u| u["state"] == "running").await;
        Some(first)
    };
    f.peer.finish().await;
    settled("previous connection detached", async {
        while f.server.uses(&f.id) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    f.peer = peer;
    if v2 {
        f.peer
            .ok(
                "initialize",
                json!({
                    "protocolVersion":2,"info":{"name":"test","version":"1"},
                    "capabilities":{"_meta":{"ai.lody/goal":{"version":1}}}
                }),
            )
            .await;
        f.attach().await;
    } else {
        f.peer.ok("initialize", json!({
            "protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"goal":{"version":1}}}}
        })).await;
        f.peer
            .ok(
                "session/resume",
                json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
            )
            .await;
    }
    let target = json!({"sessionId":f.id,"branchId":"main"});
    if matches!(write, GoalWrite::V2Resume) {
        let setup = f.send("/goal set Reach orbit").await;
        f.peer.accepted(setup).await;
        let call = f.call().await;
        assert_ok(&native.rpc("session.goal.pause", target.clone()).await);
        call.send(Ok(())).unwrap();
        f.session().idle("main").await.unwrap();
        f.peer.wait_update(|u| u["stopReason"] == "end_turn").await;
    }
    let first = if cancel || !v2 {
        held
    } else {
        Some(f.hold().await)
    };
    let session = f.session();
    let before = session.sequence("main").unwrap();
    let mut change = dim_goal::testing::hold_stage(
        &f.id,
        "main",
        dim_goal::testing::Stage::Change,
        before,
        None,
    );
    let goal = match write {
        GoalWrite::V1Control | GoalWrite::V2Control => f.peer.send("session/prompt", json!({
            "sessionId":f.id,"prompt":[],
            "_meta":{"lody":{"goalControl":{"version":1,"action":"set","objective":"Reach orbit"}}}
        })).await,
        GoalWrite::V1Slash => f.peer.send("session/prompt", json!({
            "sessionId":f.id,"prompt":[{"type":"text","text":command}]
        })).await,
        _ => f.send(command).await,
    };
    if v2 {
        f.peer.accepted(goal).await;
    }
    assert!(settled("goal write", change.arrived()).await >= before);
    let archive = f
        .peer
        .send("session/archive", json!({"sessionId":f.id}))
        .await;
    if cancel {
        let empty = json!({"sessionId":f.id,"prompt":[]});
        settled("archive rejects new prompts", async {
            loop {
                let id = f.peer.send("session/prompt", empty.clone()).await;
                let reply = f.peer.reply(id).await;
                if reply["error"]["code"] == -32002 {
                    break;
                }
                assert_eq!(reply["error"]["code"], -32602, "{reply}");
            }
        })
        .await;
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
    }
    tokio::select! {
        request = relay.calls.recv() => {
            panic!("premature stop during goal write: {:?}", request.unwrap().0)
        },
        () = async {
            for _ in 0..8 {
                f.peer.ok("session/list",json!({})).await;
            }
        } => {}
    }
    let first = match first {
        Some(first) => first,
        None => {
            let mut input = target.clone();
            input["text"] = json!("hold the turn while the goal is queued");
            assert_ok(&native.rpc("session.submit", input).await);
            f.call().await
        }
    };
    change.release();
    let (withdraw, release) = relay.next("session.input.withdraw").await;
    let events = branch_events(&session, "main", ..).await.unwrap();
    let queued = events.iter().find(|event| event.sequence > before && matches!(&event.kind,
        EventKind::InputMessage(data) if data.mode == Some(dim_agent_types::InputMode::Queue)
            && data.user.is_none()
    )).unwrap();
    assert_eq!(withdraw["inputId"], queued.id);
    release.send(()).unwrap();
    let (_, release) = relay.next("session.stop").await;
    release.send(()).unwrap();
    if !v2 {
        let reply = f.peer.reply(goal).await;
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    }
    tokio::select! {
        _ = f.calls.recv() => panic!("goal started a second model call"),
        reply = f.peer.reply(archive) => assert_eq!(reply["result"],json!({}),"{reply}"),
    }
    assert!(first.is_closed());
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputDeleted(d) if d.input_id == queued.id))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == queued.id))
    );
    assert!(f.calls.try_recv().is_err());
    if !v2 {
        f.peer.updates.clear();
        f.peer
            .ok(
                "session/load",
                json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
            )
            .await;
        assert!(
            f.peer
                .updates
                .iter()
                .any(|u| u["content"]["text"] == "first"),
            "{:?}",
            f.peer.updates
        );
    }
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId":f.id}))
            .await,
    );
    let goal = native.rpc("session.goal.get", target).await;
    assert_eq!(goal["result"]["goal"]["status"]["kind"], "paused", "{goal}");
    drop(native);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_waits_for_goal_set() {
    archive_during_goal_write(GoalWrite::V2Set).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_waits_for_goal_resume() {
    archive_during_goal_write(GoalWrite::V2Resume).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_keeps_waiting_for_goal_set_after_cancel() {
    archive_during_goal_write(GoalWrite::V2Cancel).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v1_waits_for_goal_set() {
    archive_during_goal_write(GoalWrite::V1Control).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v1_waits_for_slash_goal_set() {
    archive_during_goal_write(GoalWrite::V1Slash).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_waits_for_goal_control() {
    archive_during_goal_write(GoalWrite::V2Control).await;
}
