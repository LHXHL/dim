use super::*;
use dim_agent_capabilities::agent_loop::input_queue::{
    CheckCancelled, SubmitCheckReply, SubmitCheckRequest, SubmitChecks,
};
use dim_agent_capabilities::host::HostError;
use dim_agent_runtime::testing::branch_events;
use dim_agent_runtime::{Feature, Names};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::sync::Mutex;

#[derive(Default)]
struct SubmitGate {
    entered: Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

impl SubmitGate {
    fn hold(
        &self,
    ) -> (
        tokio::sync::mpsc::UnboundedReceiver<()>,
        Arc<tokio::sync::Semaphore>,
    ) {
        let (entered, started) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.entered.lock().unwrap() = Some(entered);
        *self.gate.lock().unwrap() = Some(gate.clone());
        (started, gate)
    }

    fn clear(&self) {
        *self.entered.lock().unwrap() = None;
        *self.gate.lock().unwrap() = None;
    }

    async fn check(
        self: Arc<Self>,
        _request: SubmitCheckRequest,
        _cancelled: CheckCancelled,
    ) -> Result<SubmitCheckReply, HostError> {
        let gate = self.gate.lock().unwrap().clone();
        if let Some(entered) = self.entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
        Ok(SubmitCheckReply::Proceed {
            blocks: Vec::new(),
            warnings: Vec::new(),
        })
    }
}

struct SubmitGatePart {
    checks: Key<SubmitChecks>,
    gate: Arc<SubmitGate>,
}

impl DynPlugin for SubmitGatePart {
    fn name(&self) -> &str {
        "StopSubmissionGate"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.checks.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let checks = ctx.require_at(&self.checks)?;
            let gate = self.gate.clone();
            checks.register(ctx, "stop-submission-gate".to_owned(), move |request, c| {
                let gate = gate.clone();
                Box::pin(async move { gate.check(request, c).await })
            })?;
            Ok(Effect::Done)
        })
    }
}

async fn launch_with_gate(gate: Arc<SubmitGate>) -> (RunningServer, dim_agent_runtime::Agent) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    builder.require_feature(Feature::new("StopSubmissionGate").session(
        "StopSubmissionGate",
        move |names: &Names<'_>| {
            Ok(Box::new(SubmitGatePart {
                checks: names.key()?,
                gate: gate.clone(),
            }))
        },
    ));
    let socket_dir = private_temp_dir("dim-stop-sub-");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    hold_temp_dir(socket_dir);
    let agent = server.agent().unwrap();
    (server, agent)
}

async fn wait_connections(client: &mut Client, expected: usize) {
    settled("server connection count", async {
        loop {
            let ping = client.rpc("daemon.ping", json!({})).await;
            assert_ok(&ping);
            if ping["result"]["connections"] == expected {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_before_submit_refuses_and_blocks_later_submission() {
    let gate = Arc::new(SubmitGate::default());
    let (server, agent) = launch_with_gate(gate).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == "session.stop.submissionId")
    );
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    let before = session.sequence("main").unwrap();
    let submission_id = uuid::Uuid::new_v4().to_string();

    for _ in 0..2 {
        let stopped = client
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": submission_id}),
            )
            .await;
        assert_eq!(
            stopped["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{stopped}"
        );
    }
    assert_eq!(session.sequence("main").unwrap(), before);

    let refused = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": submission_id,
                "text": "should not run",
            }),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "submission_cancelled",
        "{refused}"
    );
    assert_eq!(session.sequence("main").unwrap(), before);
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId": session_id,
                "submissionId": submission_id,
                "acrossBranches": true,
            }),
        )
        .await;
    assert_eq!(lookup["result"], json!({"status": "unknown"}), "{lookup}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncancelled_ordinary_submit_still_commits_after_disconnect() {
    let gate = Arc::new(SubmitGate::default());
    let (server, agent) = launch_with_gate(gate.clone()).await;
    let mut observer = Client::new_version(&server, false, 3).await;
    let mut sender = Client::new_version(&server, false, 3).await;
    let created = observer
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    assert_ok(
        &observer
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await,
    );

    let (mut entered, release) = gate.hold();
    let submission_id = uuid::Uuid::new_v4().to_string();
    let _request_id = sender
        .send(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": submission_id,
                "text": "persist after disconnect",
            }),
        )
        .await;
    settled("submit entered check gate", entered.recv())
        .await
        .unwrap();
    gate.clear();

    drop(sender);
    wait_connections(&mut observer, 1).await;
    release.add_permits(1);

    settled("turn finished after disconnect", async {
        loop {
            let notice = observer.notice("session.event").await;
            if notice["params"]["event"]["type"] == "turn"
                && notice["params"]["event"]["name"] == "end"
            {
                return;
            }
        }
    })
    .await;

    let lookup = observer
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": submission_id,
            }),
        )
        .await;
    assert_eq!(lookup["result"]["status"], "accepted", "{lookup}");
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputMessage(data)
                if data.submission_id.as_deref() == Some(submission_id.as_str())
        )),
        "expected uncancelled submission to be written after disconnect"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_queued_submission_withdraws_and_follows_queue_edits() {
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["hold"],
                "permissionPolicy": {"allowedTools": ["hold"]},
            }),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await,
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("first turn holding tool", tools.started()).await;

    let sub_a = uuid::Uuid::new_v4().to_string();
    let first_queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_a,
                "mode": "queue",
                "text": "queued first",
            }),
        )
        .await;
    assert_ok(&first_queued);
    let first_input_id = first_queued["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let sub_b = uuid::Uuid::new_v4().to_string();
    let second_queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_b,
                "mode": "queue",
                "text": "queued second",
            }),
        )
        .await;
    assert_ok(&second_queued);
    let mut latest_b = second_queued["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for text in ["edited once", "edited twice"] {
        let updated = client
            .rpc(
                "session.input.update",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "inputId": latest_b,
                    "user": {"content": [{"type": "text", "text": text}]},
                }),
            )
            .await;
        assert_eq!(updated["result"]["status"], "updated", "{updated}");
        latest_b = updated["result"]["inputId"].as_str().unwrap().to_owned();
    }

    let withdrawn_a = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_a}),
        )
        .await;
    assert_eq!(withdrawn_a["result"]["stopped"], true, "{withdrawn_a}");
    assert_eq!(
        withdrawn_a["result"]["outcome"], "withdrawn",
        "{withdrawn_a}"
    );
    let seq_a = withdrawn_a["result"]["sequence"].as_u64().unwrap();

    let repeat_a = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_a}),
        )
        .await;
    assert_eq!(
        repeat_a["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat_a}"
    );
    assert_eq!(session.sequence("main").unwrap(), seq_a);

    let withdrawn_b = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_b}),
        )
        .await;
    assert_eq!(withdrawn_b["result"]["stopped"], true, "{withdrawn_b}");
    assert_eq!(
        withdrawn_b["result"]["outcome"], "withdrawn",
        "{withdrawn_b}"
    );
    let seq_b = withdrawn_b["result"]["sequence"].as_u64().unwrap();

    tools.add_permits(1);
    session.idle("main").await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(events.iter().any(|event| {
        event.sequence == seq_a
            && matches!(&event.kind, EventKind::InputDeleted(data) if data.input_id == first_input_id)
    }));
    assert!(events.iter().any(|event| {
        event.sequence == seq_b
            && matches!(&event.kind, EventKind::InputDeleted(data) if data.input_id == latest_b)
    }));
    let turn_starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(turn_starts, 1, "withdrawn messages must not open new turns");
    let withdraws = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::InputWithdraw(_)))
        .count();
    assert_eq!(
        withdraws, 2,
        "repeat stop on already-withdrawn input must not write an empty withdraw"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_while_submit_in_checks_and_disconnect_refuses_commit() {
    let gate = Arc::new(SubmitGate::default());
    let (server, agent) = launch_with_gate(gate.clone()).await;
    let mut observer = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = observer
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    let before = session.sequence("main").unwrap();

    let (mut entered, release) = gate.hold();
    let sub_in_flight = uuid::Uuid::new_v4().to_string();
    let req_id = stopper
        .send(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_in_flight,
                "text": "cancelled during check",
            }),
        )
        .await;
    settled("submit entered check gate", entered.recv())
        .await
        .unwrap();
    gate.clear();

    let stopped = settled(
        "stop returns without waiting for check gate",
        stopper.rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_in_flight}),
        ),
    )
    .await;
    assert_eq!(
        stopped["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{stopped}"
    );
    release.add_permits(1);
    let reply = stopper.response(req_id).await;
    assert_eq!(
        reply["error"]["data"]["appError"], "submission_cancelled",
        "{reply}"
    );
    assert_eq!(session.sequence("main").unwrap(), before);

    let sub_cross = uuid::Uuid::new_v4().to_string();
    let stopped_cross = stopper
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_cross}),
        )
        .await;
    assert_eq!(
        stopped_cross["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{stopped_cross}"
    );
    let refused_other = observer
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_cross,
                "text": "from another connection",
            }),
        )
        .await;
    assert_eq!(
        refused_other["error"]["data"]["appError"], "submission_cancelled",
        "{refused_other}"
    );
    assert_eq!(session.sequence("main").unwrap(), before);

    let (mut entered, release) = gate.hold();
    let sub_disconnect = uuid::Uuid::new_v4().to_string();
    let _req_id = stopper
        .send(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_disconnect,
                "text": "stopped then disconnected",
            }),
        )
        .await;
    settled("second submit entered check gate", entered.recv())
        .await
        .unwrap();
    gate.clear();

    let stopped_before_drop = stopper
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_disconnect}),
        )
        .await;
    assert_eq!(
        stopped_before_drop["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{stopped_before_drop}"
    );

    drop(stopper);
    wait_connections(&mut observer, 1).await;
    release.add_permits(1);

    let accepted_after_close = settled("other connection accepted once stopper drops", async {
        loop {
            let reply = observer
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": session_id,
                        "branchId": "main",
                        "submissionId": sub_cross,
                        "text": "accepted after stopper closed",
                    }),
                )
                .await;
            if reply.get("result").is_some() {
                return reply;
            }
            assert_eq!(
                reply["error"]["data"]["appError"], "submission_cancelled",
                "{reply}"
            );
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_ok(&accepted_after_close);
    session.idle("main").await.unwrap();

    let lookup_dropped = observer
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId": session_id,
                "submissionId": sub_disconnect,
                "acrossBranches": true,
            }),
        )
        .await;
    assert_eq!(
        lookup_dropped["result"],
        json!({"status": "unknown"}),
        "{lookup_dropped}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_refused_persists_across_session_unload_and_reopen() {
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let submission_id = uuid::Uuid::new_v4().to_string();

    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": submission_id}),
        )
        .await;
    assert_eq!(
        stopped["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{stopped}"
    );
    server.unload_idle_sessions().await;
    assert!(agent.get_session(&session_id).is_none());

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert_ok(&attached);
    let settled_before = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert_ok(&settled_before);
    let before = settled_before["result"]["sequence"].as_u64().unwrap();

    let refused = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": submission_id,
                "text": "must still be refused after reopen",
            }),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "submission_cancelled",
        "{refused}"
    );
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": session_id, "branchId": "main", "after": 0, "limit": 64}),
        )
        .await;
    assert_ok(&history);
    assert_eq!(history["result"]["through"].as_u64().unwrap(), before);
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId": session_id,
                "submissionId": submission_id,
                "acrossBranches": true,
            }),
        )
        .await;
    assert_eq!(lookup["result"], json!({"status": "unknown"}), "{lookup}");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_running_turn_steer_ended_and_cross_branch_lookup() {
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["branch", "hold"],
                "permissionPolicy": {"allowedTools": ["branch", "hold"]},
            }),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await,
    );

    let sub_turn1 = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": sub_turn1,
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("turn 1 holding tool", tools.started()).await;

    let sub_steer = uuid::Uuid::new_v4().to_string();
    let steer = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_steer,
                "mode": "steer",
                "text": "steer into turn 1",
            }),
        )
        .await;
    assert_ok(&steer);
    let steer_id = steer["result"]["event"]["id"].as_str().unwrap().to_owned();

    let sub_promoted = uuid::Uuid::new_v4().to_string();
    let queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_promoted,
                "mode": "queue",
                "text": "queued then promoted",
            }),
        )
        .await;
    assert_ok(&queued);
    let queued_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let promoted = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "inputId": queued_id,
                "steer": {"content": [{"type": "text", "text": "promoted steer"}]},
            }),
        )
        .await;
    assert_eq!(promoted["result"]["status"], "deleted", "{promoted}");
    let promoted_steer_id = promoted["result"]["steer"]["inputId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut awaiting_applied = std::collections::HashSet::from([steer_id, promoted_steer_id]);
    settled("steer and promoted inputs applied", async {
        while !awaiting_applied.is_empty() {
            let notice = client.notice("session.event").await;
            let event = &notice["params"]["event"];
            if event["type"] == "input"
                && event["name"] == "applied"
                && let Some(input_id) = event["data"]["input_id"].as_str()
            {
                awaiting_applied.remove(input_id);
            }
        }
    })
    .await;

    let before_none = session.sequence("main").unwrap();
    for foreign in [&sub_steer, &sub_promoted] {
        let reply = client
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": foreign}),
            )
            .await;
        assert_eq!(
            reply["result"],
            json!({"stopped": false, "outcome": "none"}),
            "{reply}"
        );
    }
    assert_eq!(session.sequence("main").unwrap(), before_none);
    assert!(session.state("main").unwrap().running);

    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_turn1}),
        )
        .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    let settled_seq = stopped["result"]["sequence"].as_u64().unwrap();
    assert!(!session.state("main").unwrap().running);

    let repeat = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_turn1}),
        )
        .await;
    assert_eq!(
        repeat["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat}"
    );
    assert_eq!(session.sequence("main").unwrap(), settled_seq);

    let sub_completed = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": sub_completed,
                    "mode": "queue",
                    "text": "complete normally",
                }),
            )
            .await,
    );
    session.idle("main").await.unwrap();

    let sub_next = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": sub_next,
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("next turn holding tool", tools.started()).await;
    let before_stale = session.sequence("main").unwrap();
    let stale_while_next_runs = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_completed}),
        )
        .await;
    assert_eq!(
        stale_while_next_runs["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{stale_while_next_runs}"
    );
    assert_eq!(session.sequence("main").unwrap(), before_stale);
    assert!(session.state("main").unwrap().running);
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    let settled_seq = session.sequence("main").unwrap();

    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": session_id,
                "parentBranchId": "main",
                "at": settled_seq,
                "prompt": "child work",
            }),
        )
        .await;
    assert_ok(&created_branch);
    let child = created_branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();

    let sub_child = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": child,
                    "submissionId": sub_child,
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("child turn holding tool", tools.started()).await;

    let wrong_branch = client
        .rpc(
            "session.stop",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": sub_child,
            }),
        )
        .await;
    assert_eq!(
        wrong_branch["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{wrong_branch}"
    );
    assert!(session.state(&child).unwrap().running);

    let stopped_child = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_child}),
        )
        .await;
    assert_eq!(stopped_child["result"]["stopped"], true, "{stopped_child}");
    assert_eq!(
        stopped_child["result"]["outcome"], "turnStopped",
        "{stopped_child}"
    );
    assert!(!session.state(&child).unwrap().running);

    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": session_id, "branchId": child}),
            )
            .await,
    );
    let on_ended = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_child}),
        )
        .await;
    assert_eq!(
        on_ended["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{on_ended}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_released_submission_waiting_on_manual_compaction() {
    use super::branch_context::{CompactionGate, launch_context};

    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let gate = Arc::new(CompactionGate {
        tools: Some(tools.clone()),
        ..Default::default()
    });
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["hold"],
                "permissionPolicy": {"allowedTools": ["hold"]},
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&session_id).unwrap();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await,
    );

    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": session_id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(24),
                    }),
                )
                .await,
        );
        session.idle("main").await.unwrap();
    }

    let turns_before = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();

    let compact_req = client
        .send(
            "session.context.compact",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction running", gate.ready.notified()).await;

    let sub_released = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": sub_released,
                    "mode": "steer",
                    "text": "released during compaction",
                }),
            )
            .await,
    );

    let sub_next = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": sub_next,
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );

    let stopped = settled(
        "stop released submission without waiting for compaction",
        client.rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_released}),
        ),
    )
    .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );

    let repeat_before_finish = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_released}),
        )
        .await;
    assert_eq!(
        repeat_before_finish["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat_before_finish}"
    );

    gate.proceed.notify_one();
    let compact_reply = client.response(compact_req).await;
    assert_ok(&compact_reply);
    assert_eq!(
        compact_reply["result"]["status"], "completed",
        "{compact_reply}"
    );

    settled("queued next message opens its own turn", tools.started()).await;

    let stop_old_during_next = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub_released}),
        )
        .await;
    assert_eq!(
        stop_old_during_next["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{stop_old_during_next}"
    );
    assert!(session.state("main").unwrap().running);

    tools.add_permits(1);
    session.idle("main").await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    let turns_after = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(
        turns_after,
        turns_before + 1,
        "only the queued follow-up should open a turn"
    );
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::ContextCompaction(data)
            if matches!(data.outcome, dim_agent_types::ContextCompactionResult::Completed { .. })
    )));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_validation_legacy_compatibility_and_fifo_cap() {
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut v3 = Client::new_version(&server, false, 3).await;
    let mut v2 = Client::new_version(&server, false, 2).await;
    let created = v2
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let valid_uuid = uuid::Uuid::new_v4().to_string();

    for invalid in [
        json!({
            "sessionId": session_id,
            "turnId": "turn-1",
            "submissionId": valid_uuid,
        }),
        json!({"sessionId": session_id, "submissionId": "not-a-uuid"}),
        json!({"sessionId": session_id, "submissionId": ""}),
        json!({"sessionId": session_id, "submissionId": null}),
    ] {
        let reply = v3.rpc("session.stop", invalid.clone()).await;
        assert_eq!(reply["error"]["code"], -32602, "{invalid}: {reply}");
    }

    let v2_rejected = v2
        .rpc(
            "session.stop",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": valid_uuid,
            }),
        )
        .await;
    assert_eq!(v2_rejected["error"]["code"], -32602, "{v2_rejected}");

    let bare_stop = v3
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert_ok(&bare_stop);
    assert!(bare_stop["result"]["sequence"].as_u64().is_some());
    assert!(bare_stop["result"].get("stopped").is_none(), "{bare_stop}");
    assert!(bare_stop["result"].get("outcome").is_none(), "{bare_stop}");

    let turn_stop = v3
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "branchId": "main", "turnId": "missing"}),
        )
        .await;
    assert_eq!(
        turn_stop["result"],
        json!({"stopped": false}),
        "{turn_stop}"
    );

    let mut ids = Vec::with_capacity(1025);
    for _ in 0..1025 {
        let id = uuid::Uuid::new_v4().to_string();
        let reply = v3
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": id}),
            )
            .await;
        assert_eq!(
            reply["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{reply}"
        );
        ids.push(id);
    }

    for retained in [&ids[1], &ids[1024]] {
        let refused = v3
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": retained,
                    "text": "still cancelled",
                }),
            )
            .await;
        assert_eq!(
            refused["error"]["data"]["appError"], "submission_cancelled",
            "{refused}"
        );
    }

    let evicted = v3
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": ids[0],
                "text": "oldest evicted",
            }),
        )
        .await;
    assert_ok(&evicted);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_refused_precedes_branch_not_default_and_preserves_existing_receipt() {
    let gate = Arc::new(SubmitGate::default());
    let (server, agent) = launch_with_gate(gate.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&session_id).unwrap();

    let existing_sub = uuid::Uuid::new_v4().to_string();
    let existing = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": existing_sub,
                "text": "already written on main",
            }),
        )
        .await;
    assert_ok(&existing);
    session.idle("main").await.unwrap();
    let at = session.sequence("main").unwrap();

    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": session_id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "child branch",
            }),
        )
        .await;
    assert_ok(&created_branch);
    let child = created_branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();

    let refused_child_stop = client
        .rpc(
            "session.stop",
            json!({
                "sessionId": session_id,
                "branchId": child,
                "submissionId": existing_sub,
            }),
        )
        .await;
    assert_eq!(
        refused_child_stop["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{refused_child_stop}"
    );

    let sub = uuid::Uuid::new_v4().to_string();
    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": session_id, "submissionId": sub}),
        )
        .await;
    assert_eq!(
        stopped["result"],
        json!({"stopped": true, "outcome": "refused"}),
        "{stopped}"
    );

    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": session_id, "branchId": child}),
            )
            .await,
    );

    for across in [false, true] {
        for branch in ["main", child.as_str()] {
            let rejected = client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": session_id,
                        "branchId": branch,
                        "submissionId": sub,
                        "text": "refused regardless of default branch",
                        "requireDefault": true,
                        "acrossBranches": across,
                    }),
                )
                .await;
            assert_eq!(
                rejected["error"]["data"]["appError"], "submission_cancelled",
                "branch={branch} across={across}: {rejected}"
            );
        }
    }

    let retry_across = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": child,
                "submissionId": existing_sub,
                "text": "retry existing",
                "requireDefault": true,
                "acrossBranches": true,
            }),
        )
        .await;
    assert_ok(&retry_across);
    assert_eq!(retry_across["result"]["event"], existing["result"]["event"]);
    assert_eq!(retry_across["result"]["branchId"], "main");
    assert_eq!(retry_across["result"]["inserted"], false);

    let retry_local = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "submissionId": existing_sub,
                "text": "retry existing local",
                "requireDefault": true,
            }),
        )
        .await;
    assert_ok(&retry_local);
    assert_eq!(retry_local["result"]["event"], existing["result"]["event"]);

    for across in [false, true] {
        assert_ok(
            &client
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId": session_id, "branchId": "main"}),
                )
                .await,
        );
        let in_flight_sub = uuid::Uuid::new_v4().to_string();
        let (mut entered, release) = gate.hold();
        let req = client
            .send(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": in_flight_sub,
                    "text": "cancelled and moved during check",
                    "requireDefault": true,
                    "acrossBranches": across,
                }),
            )
            .await;
        settled("in-flight submit entered check gate", entered.recv())
            .await
            .unwrap();
        gate.clear();

        let stopped = client
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": in_flight_sub}),
            )
            .await;
        assert_eq!(
            stopped["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{stopped}"
        );
        assert_ok(
            &client
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId": session_id, "branchId": child}),
                )
                .await,
        );
        release.add_permits(1);
        let reply = client.response(req).await;
        assert_eq!(
            reply["error"]["data"]["appError"], "submission_cancelled",
            "across={across}: {reply}"
        );
    }

    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": session_id, "branchId": child}),
            )
            .await,
    );
    let on_ended = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": child,
                "submissionId": sub,
                "text": "refused even on ended branch",
            }),
        )
        .await;
    assert_eq!(
        on_ended["error"]["data"]["appError"], "submission_cancelled",
        "{on_ended}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_stops_at_fifo_cap_preserve_linearizable_cancellations() {
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let mut other = Client::new_version(&server, false, 3).await;
    let created = stopper
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let mut ids = Vec::with_capacity(1024);
    for _ in 0..1024 {
        let id = uuid::Uuid::new_v4().to_string();
        let reply = stopper
            .rpc(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": id}),
            )
            .await;
        assert_eq!(
            reply["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{reply}"
        );
        ids.push(id);
    }

    let mut oldest = ids[0].clone();
    let mut second_oldest = ids[1].clone();
    let mut next_index = 2usize;

    for _ in 0..16 {
        let fresh = uuid::Uuid::new_v4().to_string();
        let req_fresh = stopper
            .send(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": fresh}),
            )
            .await;
        let req_oldest = stopper
            .send(
                "session.stop",
                json!({"sessionId": session_id, "submissionId": oldest}),
            )
            .await;
        let reply_fresh = stopper.response(req_fresh).await;
        let reply_oldest = stopper.response(req_oldest).await;
        assert_eq!(
            reply_fresh["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{reply_fresh}"
        );
        assert_eq!(
            reply_oldest["result"],
            json!({"stopped": true, "outcome": "refused"}),
            "{reply_oldest}"
        );

        let refused_fresh = other
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": fresh,
                    "text": "fresh must stay cancelled",
                }),
            )
            .await;
        assert_eq!(
            refused_fresh["error"]["data"]["appError"], "submission_cancelled",
            "{refused_fresh}"
        );

        let check_oldest = other
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": oldest,
                    "text": "check oldest",
                }),
            )
            .await;
        let check_second = other
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "submissionId": second_oldest,
                    "text": "check second oldest",
                }),
            )
            .await;
        let oldest_cancelled =
            check_oldest["error"]["data"]["appError"] == json!("submission_cancelled");
        let second_cancelled =
            check_second["error"]["data"]["appError"] == json!("submission_cancelled");
        assert!(
            oldest_cancelled ^ second_cancelled,
            "exactly one of oldest ({check_oldest}) and second_oldest ({check_second}) must stay cancelled"
        );
        if oldest_cancelled {
            oldest = ids[next_index].clone();
            second_oldest = ids[next_index + 1].clone();
            next_index += 2;
        } else {
            oldest = second_oldest;
            second_oldest = ids[next_index].clone();
            next_index += 1;
        }
    }

    server.shutdown();
    server.join().await.unwrap();
}
