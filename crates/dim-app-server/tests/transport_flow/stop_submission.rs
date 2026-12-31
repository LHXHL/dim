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
pub(super) struct SubmitGate {
    entered: Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

impl SubmitGate {
    pub(super) fn install(self: &Arc<Self>, builder: &mut AgentBuilder) {
        let gate = self.clone();
        builder.require_feature(Feature::new("StopSubmissionGate").session(
            "StopSubmissionGate",
            move |names: &Names<'_>| {
                Ok(Box::new(SubmitGatePart {
                    checks: names.key()?,
                    gate: gate.clone(),
                }))
            },
        ));
    }

    pub(super) fn hold(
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

    pub(super) fn clear(&self) {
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
    gate.install(&mut builder);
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
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "warmup",
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await,
    );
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
    unload_session(&server, &session_id).await;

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
                        "text": "hello ".repeat(160),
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
    let submitted_released = client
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
        .await;
    assert_ok(&submitted_released);
    let released_input_id = submitted_released["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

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
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == released_input_id
    )));
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputConsumed(data) if data.input_id == released_input_id
        )),
        "deleted unstarted submission must not be consumed by a later turn"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind, EventKind::StopInterrupt(_))),
        "deleting an unstarted submission must not write stop/interrupt"
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_withdrawal_allows_edit_before_dispatch() {
    edit_during_ordinary_withdrawal(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_stop_follows_edit_during_ordinary_withdrawal() {
    edit_during_ordinary_withdrawal(true).await;
}

async fn edit_during_ordinary_withdrawal(stop: bool) {
    use dim_agent_capabilities::agent_loop::input_queue::{InputQueue, InputUpdate, Withdrawal};
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;
    use dim_agent_types::{InputMode, InputWithdrawData, ROOT_BRANCH_ID};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = super::deletion::session(&mut client).await;
    let session = agent.get_session(&sid).unwrap();
    let mut running = hold_first_preparation(&sid, ROOT_BRANCH_ID);
    session
        .submit("A".into(), InputMode::Queue, ROOT_BRANCH_ID)
        .await
        .unwrap();
    settled("first turn running", running.arrived()).await;
    let submission = uuid::Uuid::new_v4().to_string();
    let mut params = json!({"sessionId":sid,"branchId":ROOT_BRANCH_ID,"text":"B","mode":"queue"});
    if stop {
        params["submissionId"] = json!(submission);
    }
    let queued = client.rpc("session.submit", params).await;
    assert_ok(&queued);
    let input = queued["result"]["event"]["id"].as_str().unwrap();
    let line = session.line(ROOT_BRANCH_ID).unwrap();
    line.reached(line.timeline().committed()).await.unwrap();
    let queue = line.service::<InputQueue>().unwrap();
    let mut gate = hold_publication(&sid, ROOT_BRANCH_ID, "input/withdraw");
    let withdraw = queue.withdraw(InputWithdrawData {
        input_id: input.into(),
        reason: None,
        steer: None,
    });
    tokio::pin!(withdraw);
    assert!(futures_util::poll!(&mut withdraw).is_pending());
    settled("ordinary withdrawal committed", gate.arrived()).await;
    let through = line.timeline().committed();
    let edit = queue.update(
        serde_json::from_value(json!({
            "inputId":input, "user":{"content":[{"type":"text","text":"edited B"}]},
        }))
        .unwrap(),
    );
    tokio::pin!(edit);
    tokio::select! {
        result = &mut edit => panic!("edit finished before publication: {result:?}"),
        committed = tokio::time::timeout(Duration::from_secs(5), async {
            while line.timeline().committed() == through {
                tokio::task::yield_now().await;
            }
        }) => committed.expect("ordinary withdrawal blocked the edit commit"),
    }
    gate.release();
    let updated = settled("edit returned", edit).await.unwrap();
    let InputUpdate::Updated { input_id, .. } = updated.update else {
        panic!("{updated:?}")
    };
    assert_eq!(
        settled("withdraw returned", withdraw)
            .await
            .unwrap()
            .withdrawal,
        Withdrawal::NotHeld
    );
    if stop {
        let stopped = client
            .rpc(
                "session.stop",
                json!({"sessionId":sid,"branchId":ROOT_BRANCH_ID,"submissionId":submission}),
            )
            .await;
        assert_eq!(stopped["result"]["outcome"], "withdrawn", "{stopped}");
        let events = branch_events(&session, ROOT_BRANCH_ID, ..).await.unwrap();
        let withdrawn: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::InputWithdraw(data) => Some(data.input_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, [input, input_id.as_str()]);
    }
    running.release();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edit_while_stop_waits_still_withdraws_latest_version() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let submission = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", tools.started()).await;
    let queued = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "B",
                "submissionId": submission,
            }),
        )
        .await;
    assert_ok(&queued);
    let original_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    line.reached(line.timeline().committed()).await.unwrap();
    let mut gate = hold_publication(id, "main", "input/message");
    let stop = json!({"sessionId": id, "branchId": "main", "submissionId": submission});
    client
        .send(
            "session.submit",
            json!({
                "sessionId": id, "branchId": "main", "text": "C", "mode": "queue",
            }),
        )
        .await;
    settled("publication gate arrived", gate.arrived()).await;
    let through = line.timeline().committed();
    let edit = client
        .send(
            "session.input.update",
            json!({
                "sessionId": id,
                "branchId": "main",
                "inputId": original_id,
                "user": {"content": [{"type": "text", "text": "edited B"}]},
            }),
        )
        .await;
    settled("edit committed before publication", async {
        while line.timeline().committed() < through + 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let stopping = stopper.send("session.stop", stop).await;
    gate.release();
    let updated = client.response(edit).await;
    assert_eq!(updated["result"]["status"], "updated", "{updated}");
    let reply = stopper.response(stopping).await;
    let replacement_id = updated["result"]["inputId"].as_str().unwrap();
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId": id,
                "acrossBranches": true,
                "submissionId": submission,
            }),
        )
        .await;
    assert_eq!(reply["result"]["stopped"], true, "{reply}");
    assert_eq!(reply["result"]["outcome"], "withdrawn", "{reply}");
    assert!(reply["result"]["sequence"].as_u64().is_some(), "{reply}");
    assert_eq!(lookup["result"]["state"], "deleted", "{lookup}");
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let consumed = events.iter().any(|event| {
        matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == replacement_id)
    });
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert!(!consumed, "edited B must not be consumed");
    assert_eq!(starts, 2, "edited B must not start a turn");
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputWithdraw(data) if data.input_id == original_id
        )),
        "stop after committed edit must not write a stale withdraw for the replaced id"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_end_before_submission_withdrawal_writes_no_withdrawal() {
    submission_end_race(false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_withdrawal_before_edit_and_branch_end_wins() {
    submission_end_race(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_end_before_submission_deletion_deletes_once() {
    submission_end_race(true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_deletion_before_branch_end_deletes_once() {
    submission_end_race(true, false).await;
}

async fn held_submission_branch(
    store: &super::deletion::Store,
) -> (
    RunningServer,
    Client,
    dim_agent_runtime::Session,
    String,
    StoppingHoldTool,
) {
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    let held = StoppingHoldTool::default();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(), "tools": ["hold"],
                "permissionPolicy": {"allowedTools": ["hold"]},
            }),
        )
        .await;
    assert_ok(&created);
    let session = agent
        .get_session(created["result"]["sessionId"].as_str().unwrap())
        .unwrap();
    let child = session
        .branch(
            "main".into(),
            0,
            dim_agent_runtime::BranchOptions {
                prompt: "tool:hold {}".into(),
                source: dim_agent_types::BranchSource::Host {
                    operation_id: "open".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    settled("child in tools", held.entered.notified()).await;
    (server, client, session, child, held)
}

async fn submission_end_race(released: bool, end_first: bool) {
    use dim_agent_capabilities::agent_loop::testing::hold_external_stop;
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, mut client, session, child, held) = held_submission_branch(&store).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let id = session.id();
    let line = session.line(&child).unwrap();
    if released {
        let interrupt = session.interrupt(&child, "stop opener".into()).unwrap();
        line.reached(interrupt).await.unwrap();
    }
    let submission = uuid::Uuid::new_v4().to_string();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id, "branchId": child, "submissionId": submission,
                "text": "B", "mode": if released { "steer" } else { "queue" },
            }),
        )
        .await;
    assert_ok(&submitted);
    let input = submitted["result"]["event"]["id"].as_str().unwrap();
    line.reached(line.timeline().committed()).await.unwrap();
    let before = end_first.then(|| hold_external_stop(input.to_owned()));
    let mut gate = hold_publication(
        id,
        &child,
        if end_first {
            "branch/end"
        } else if released {
            "input/deleted"
        } else {
            "input/withdraw"
        },
    );
    let stop = stopper
        .send(
            "session.stop",
            json!({
                "sessionId": id, "branchId": child, "submissionId": submission,
            }),
        )
        .await;
    let mut edit = None;
    let resume = if let Some((arrived, resume)) = before {
        settled("stop before commit", arrived).await.unwrap();
        Some(resume)
    } else {
        settled("stop committed", gate.arrived()).await;
        if !released {
            let (arrived, resume) = hold_external_stop(input.to_owned());
            edit = Some(
                client
                    .send(
                        "session.input.update",
                        json!({
                            "sessionId": id, "branchId": child, "inputId": input,
                            "user": {"content": [{"type": "text", "text": "edited B"}]},
                        }),
                    )
                    .await,
            );
            settled("edit waits for withdrawal", arrived).await.unwrap();
            resume.send(()).unwrap();
        }
        None
    };
    let mut closed = dim_agent_capabilities::timeline_tree::testing::hold_end_record(id, &child);
    let ending = tokio::spawn({
        let session = session.clone();
        let child = child.clone();
        async move {
            session
                .end_branch(
                    &child,
                    dim_agent_types::BranchSource::Host {
                        operation_id: "end".into(),
                    },
                )
                .await
        }
    });
    if let Some(resume) = resume {
        settled("branch end committed", gate.arrived()).await;
        let through = line.timeline().committed();
        resume.send(()).unwrap();
        tokio::select! {
            reply = settled("stop response", stopper.response(stop)) => {
                assert_eq!(reply["result"]["outcome"], "none", "{reply}");
            }
            _ = async {
                while line.timeline().committed() == through {
                    tokio::task::yield_now().await;
                }
            } => {
                panic!("stop committed another event after branch end");
            }
        }
    } else {
        settled("branch end behind stop", async {
            while !line.ended() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        gate.release();
        let reply = settled("stop response", stopper.response(stop)).await;
        let expected = if released { "turnStopped" } else { "withdrawn" };
        assert_eq!(reply["result"]["outcome"], expected, "{reply}");
    }
    gate.release();
    if let Some(edit) = edit {
        let updated = client.response(edit).await;
        assert_eq!(updated["result"]["status"], "notHeld", "{updated}");
    }
    held.release.notify_one();
    settled("branch closed", closed.arrived()).await;
    closed.release();
    settled("branch ended", ending).await.unwrap().unwrap();
    let events = dim_agent_runtime::testing::timeline_events(
        line.timeline(),
        dim_agent_runtime::TimelineQueryScope::Branch,
        ..,
    )
    .await
    .unwrap();
    let withdrawals = events.iter().filter(
        |event| matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == input),
    );
    assert_eq!(withdrawals.count(), usize::from(!end_first && !released));
    let deletions = events.iter().filter(
        |event| matches!(&event.kind, EventKind::InputDeleted(data) if data.input_id == input),
    );
    assert_eq!(deletions.count(), 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_stop_waits_for_withdrawal_after_waiter_drops() {
    withdrawal_wait(WithdrawalWait::Dropped).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_reload_during_submission_stop() {
    withdrawal_wait(WithdrawalWait::ReloadStop).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_reload_during_edit() {
    withdrawal_wait(WithdrawalWait::ReloadEdit).await;
}

enum WithdrawalWait {
    Dropped,
    ReloadStop,
    ReloadEdit,
}

async fn withdrawal_wait(case: WithdrawalWait) {
    use dim_agent_capabilities::agent_loop::{
        SubmissionStopOutcome, input_queue::InputQueue, stop_submission,
        testing::hold_external_stop,
    };
    use dim_agent_capabilities::timeline_tree::session_tree;
    use dim_agent_runtime::AgentError;
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, _client, session, child, held) = held_submission_branch(&store).await;
    let line = session.line(&child).unwrap();
    let tree = session_tree(&session).unwrap();
    let queued = session
        .submit("B".into(), dim_agent_types::InputMode::Queue, &child)
        .await
        .unwrap();
    line.reached(queued.sequence).await.unwrap();
    let mut gate = hold_publication(session.id(), &child, "input/withdraw");
    let queue = line.service::<InputQueue>().unwrap();
    if matches!(case, WithdrawalWait::ReloadEdit) {
        let stop = stop_submission(&line, &tree, &queued.id, queued.sequence, None);
        tokio::pin!(stop);
        assert!(futures_util::poll!(&mut stop).is_pending());
        settled("stop committed", gate.arrived()).await;
    } else {
        let withdrawal = queue.withdraw(dim_agent_types::InputWithdrawData {
            input_id: queued.id.clone(),
            reason: None,
            steer: None,
        });
        tokio::pin!(withdrawal);
        assert!(futures_util::poll!(&mut withdrawal).is_pending());
        settled("withdrawal committed", gate.arrived()).await;
    }
    let through = line.timeline().committed();
    let stop = {
        let line = line.clone();
        let queued = queued.clone();
        async move { stop_submission(&line, &tree, &queued.id, queued.sequence, None).await }
    };
    let mut stop = Box::pin(stop);
    let runtime = tokio::runtime::Handle::current();
    let (done, result) = tokio::sync::oneshot::channel();
    let resume = if matches!(case, WithdrawalWait::ReloadEdit) {
        let (arrived, resume) = hold_external_stop(queued.id.clone());
        let request = serde_json::from_value(json!({
            "inputId": queued.id,
            "user": {"content": [{"type": "text", "text": "edited B"}]},
        }))
        .unwrap();
        std::thread::spawn(move || {
            let edit = runtime.block_on(queue.update(request));
            done.send(edit).unwrap();
        });
        settled("edit waiting for withdrawal", arrived)
            .await
            .unwrap();
        Some(resume)
    } else {
        assert!(futures_util::poll!(&mut stop).is_pending());
        None
    };
    assert_eq!(line.timeline().committed(), through);
    if matches!(case, WithdrawalWait::Dropped) {
        gate.release();
        assert_eq!(
            settled("stop after dropped waiter", stop).await.unwrap(),
            SubmissionStopOutcome::None
        );
    } else {
        let id = session
            .branch_diagnostics(&child)
            .unwrap()
            .plugins
            .iter()
            .find(|part| part.name == "InputQueue")
            .unwrap()
            .id;
        let view = server.root().view(id).unwrap();
        let restart = view.restart();
        tokio::pin!(restart);
        tokio::select! {
            result = &mut restart => panic!("restart finished before publication: {result:?}"),
            _ = settled("old queue unloaded", async {
                while line.service::<InputQueue>().is_ok() {
                    tokio::task::yield_now().await;
                }
            }) => {}
        }
        gate.release();
        settled("queue restarted", restart).await.unwrap();
        line.reached(through).await.unwrap();
        if let Some(resume) = resume {
            resume.send(()).unwrap();
            let edit = tokio::time::timeout(Duration::from_secs(5), result)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(edit, Err(AgentError::Closed(_))), "{edit:?}");
        } else {
            let (send, recv) = tokio::sync::oneshot::channel();
            let handle = tokio::runtime::Handle::current();
            std::thread::spawn(move || send.send(handle.block_on(stop)).unwrap());
            let stopped = tokio::time::timeout(Duration::from_secs(5), recv)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(
                    stopped,
                    Ok(SubmissionStopOutcome::None)
                        | Err(AgentError::Closed(_) | AgentError::Reloading(_))
                ),
                "{stopped:?}"
            );
        }
    }
    let events = branch_events(&session, &child, ..).await.unwrap();
    let withdrawals = events.iter().filter(
        |event| matches!(&event.kind, EventKind::InputWithdraw(data) if data.input_id == queued.id),
    );
    assert_eq!(withdrawals.count(), 1);
    held.release.notify_one();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_stop_interrupted_before_branch_close_never_returns_none() {
    use dim_agent_capabilities::agent_loop::{SubmissionStopOutcome, stop_submission};
    use dim_agent_capabilities::timeline_tree::{SessionTreeExt, session_tree};
    let store = super::deletion::Store::new();
    let (server, _client, session, child, held) = held_submission_branch(&store).await;
    let line = session.line(&child).unwrap();
    let tree = session_tree(&session).unwrap();
    let events = branch_events(&session, &child, ..).await.unwrap();
    let opener = events
        .iter()
        .find(|event| matches!(event.kind, EventKind::InputMessage(_)))
        .unwrap();
    let stop = stop_submission(&line, &tree, &opener.id, opener.sequence, None);
    tokio::pin!(stop);
    let mut gate = dim_app_server::storage::timeline_testing::hold_publication(
        session.id(),
        &child,
        "stop/interrupt",
    );
    tokio::select! {
        _ = settled("interrupt committed", gate.arrived()) => {},
        result = &mut stop => panic!("stop returned before interrupt publication: {result:?}"),
    }
    let mut closed =
        dim_agent_capabilities::timeline_tree::testing::hold_end_record(session.id(), &child);
    let ending = tokio::spawn(async move {
        session
            .end_branch(
                &child,
                dim_agent_types::BranchSource::Host {
                    operation_id: "end".into(),
                },
            )
            .await
    });
    settled("end committed", async {
        while !line.ended() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    gate.release();
    held.release.notify_one();
    settled("branch closed", closed.arrived()).await;
    closed.release();
    settled("branch ended", ending).await.unwrap().unwrap();
    assert!(matches!(
        settled("stop after branch closed", stop).await,
        Ok(SubmissionStopOutcome::TurnStopped { .. })
            | Err(dim_agent_runtime::AgentError::PublicationUnknown(_))
    ));
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone, Default)]
struct StoppingHoldTool {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl ToolDriver for StoppingHoldTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = MockTools.definitions();
        definitions.push(ToolDefinition {
            risk: Some("session".into()),
            ..dim_agent_capabilities::tool_registry::definition(
                "hold",
                "Hold until released even after turn stop",
                json!({"type": "object", "additionalProperties": false, "properties": {}}),
            )
        });
        definitions
    }

    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        if call.name != "hold" {
            return MockTools.execute(call, context, cancel);
        }
        let entered = self.entered.clone();
        let release = self.release.clone();
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            Ok(ToolResult::text("Held"))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steer_submitted_while_previous_turn_is_stopping_is_disarmed_not_started() {
    let held = StoppingHoldTool::default();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": id, "branchId": "main", "text": "tool:hold {}"}),
            )
            .await,
    );
    settled("A in tools", held.entered.notified()).await;
    let old = session.state("main").unwrap().turn_id.unwrap();
    let stop_a = stopper
        .send("session.stop", json!({"sessionId": id, "turnId": old}))
        .await;
    settled("A enters stopping phase", async {
        loop {
            let notice = client.notice("session.state").await;
            if notice["params"]["branchId"] == json!("main")
                && notice["params"]["stopping"] == json!(true)
            {
                break;
            }
        }
    })
    .await;
    let sub = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "submissionId": sub,
                    "mode": "steer",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    let stop_b = settled(
        "stop B returns before A settles",
        client.rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub}),
        ),
    )
    .await;
    assert_eq!(stop_b["result"]["stopped"], true, "{stop_b}");
    assert_eq!(stop_b["result"]["outcome"], "turnStopped", "{stop_b}");
    assert!(stop_b["result"]["sequence"].as_u64().is_some(), "{stop_b}");
    let state_during_stop = session.state("main").unwrap();
    assert!(state_during_stop.stopping);
    assert_eq!(state_during_stop.turn_id.as_deref(), Some(old.as_str()));
    held.release.notify_one();
    let ended = stopper.response(stop_a).await;
    assert_eq!(ended["result"]["stopped"], true, "{ended}");
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, 1, "disarmed steer B must not start a second turn");
    let repeat = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "submissionId": sub}),
        )
        .await;
    assert_eq!(
        repeat["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn session_with_history(
    server: &RunningServer,
    client: &mut Client,
) -> dim_agent_runtime::Session {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
                    }),
                )
                .await,
        );
        session.idle("main").await.unwrap();
    }
    session
}

async fn stop_before_delivery(
    line: &dim_agent_runtime::Line,
    hold: dim_app_server::storage::timeline_testing::HeldPublication,
) {
    let context = line.context();
    let second = context.stop("second stop".into());
    tokio::pin!(second);
    assert!(futures_util::poll!(&mut second).is_pending());
    hold.release();
    second.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_stop_does_not_cover_a_later_compaction() {
    use super::branch_context::{CompactionGate, launch_context};
    use dim_app_server::storage::timeline_testing::hold_publication;

    let server = launch_context(Some(Arc::new(CompactionGate::default()))).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
    let session = session_with_history(&server, &mut client).await;
    let id = session.id();
    let line = session.line("main").unwrap();
    let branch = json!({"sessionId": id, "branchId": "main"});
    let mut hold = hold_publication(id, "main", "stop/interrupt");
    let first = peer.send("session.stop", branch.clone()).await;
    settled("first interrupt held", hold.arrived()).await;
    let through = line.timeline().committed();
    let compact = client.send("session.context.compact", branch).await;
    wait_committed_kind(&line, through + 1, "context/compact").await;
    stop_before_delivery(&line, hold).await;
    assert_ok(&peer.response(first).await);
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
            .count(),
        2
    );
    let result = client.response(compact).await;
    assert_eq!(
        result["error"]["data"]["appError"], "compaction_cancelled",
        "{result}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_stop_is_shared_unless_a_new_input_drives_a_turn() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
    for mode in [None, Some("append"), Some("queue"), Some("steer")] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": std::env::temp_dir(), "tools": ["hold"],
                    "permissionPolicy": {"allowedTools": ["hold"]},
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = agent.get_session(id).unwrap();
        let line = session.line("main").unwrap();
        let mut hold = hold_publication(id, "main", "stop/interrupt");
        let first = peer
            .send("session.stop", json!({"sessionId": id, "branchId": "main"}))
            .await;
        settled("first interrupt held", hold.arrived()).await;
        let submit = if let Some(mode) = mode {
            let through = line.timeline().committed();
            let submit = client
                .send(
                    "session.submit",
                    json!({
                        "sessionId": id, "branchId": "main", "mode": mode, "text": "tool:hold {}",
                    }),
                )
                .await;
            wait_committed_kind(&line, through + 1, "input/message").await;
            Some(submit)
        } else {
            None
        };
        stop_before_delivery(&line, hold).await;
        assert_ok(&peer.response(first).await);
        if let Some(submit) = submit {
            assert_ok(&client.response(submit).await);
        }
        let events = branch_events(&session, "main", ..).await.unwrap();
        let drives = matches!(mode, Some("queue" | "steer"));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
                .count(),
            if drives { 2 } else { 1 },
            "{mode:?}"
        );
        if drives {
            assert!(
                events.iter().any(|event| matches!(
                    &event.kind,
                    EventKind::TurnEnd(data)
                        if matches!(data.outcome, dim_agent_types::TurnOutcome::Cancelled { .. })
                )),
                "{mode:?}"
            );
        } else {
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event.kind, EventKind::TurnStart(_)))
            );
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_finishing_before_pending_stop_still_releases_queued_followup() {
    use super::branch_context::{CompactionGate, launch_context};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let session = session_with_history(&server, &mut client).await;
    let id = session.id();
    let line = session.line("main").unwrap();
    let turns_before = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    let submitted_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "B",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&submitted_b);
    let b_id = submitted_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "C",
                    "submissionId": sub_c,
                }),
            )
            .await,
    );
    line.reached(line.timeline().committed()).await.unwrap();
    let mut hold = hold_publication(id, "main", "context/compaction");
    gate.proceed.notify_one();
    settled("compaction publication held", hold.arrived()).await;
    let through = line.timeline().committed();
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/deleted").await;
    hold.release();
    let stopped = settled("stop B completes after release", stopper.response(stop)).await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );
    let completed = client.response(compact).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    session.idle("main").await.unwrap();
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    assert_ok(&lookup);
    assert_eq!(lookup["result"]["state"], "released", "{lookup}");
    let events = branch_events(&session, "main", ..).await.unwrap();
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, turns_before + 1, "only C should open a turn");
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputConsumed(data) if data.input_id == b_id
        )),
        "deleted B must not be consumed by C"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind, EventKind::StopInterrupt(_))),
        "deleting B before compaction publishes must not write stop/interrupt"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_turn_start_unpublished_stop_cancels_before_model_and_runs_queued() {
    use super::branch_context::{CompactionGate, launch_context};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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
    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "steer",
                    "text": "B",
                    "submissionId": sub_b,
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "C",
                    "submissionId": sub_c,
                }),
            )
            .await,
    );
    line.reached(line.timeline().committed()).await.unwrap();
    let mut turn_start = hold_publication(id, "main", "turn/start");
    gate.proceed.notify_one();
    settled("turn/start held unpublished", turn_start.arrived()).await;
    let through = line.timeline().committed();
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    settled("stop/interrupt committed behind turn/start", async {
        loop {
            if line.timeline().committed() > through {
                let reply = line
                    .timeline()
                    .query(dim_agent_runtime::TimelineQuery {
                        scope: dim_agent_runtime::TimelineQueryScope::Branch,
                        from: Some(dim_agent_types::TimelinePosition {
                            branch_id: "main".into(),
                            sequence: through + 1,
                        }),
                        through: None,
                        include_publishing: true,
                        query: dim_agent_runtime::QuerySpec {
                            filter: Some(dim_agent_runtime::QueryFilter::Compare {
                                left: dim_agent_runtime::QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                comparison: dim_agent_runtime::QueryComparison::Eq,
                                right: dim_agent_runtime::QueryOperand::Value {
                                    value: json!("stop/interrupt"),
                                },
                            }),
                            select: dim_agent_runtime::QuerySelect::Events,
                            group_by: Vec::new(),
                            pick: None,
                            order_by: Vec::new(),
                        },
                        page: Some(dim_agent_runtime::QueryPage {
                            limit: std::num::NonZeroU64::MIN,
                            after: None,
                        }),
                    })
                    .await
                    .unwrap();
                if let dim_agent_runtime::QueryOutput::Events { events } = reply.result
                    && !events.is_empty()
                {
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    turn_start.release();
    let stopped = settled(
        "stop reply after turn/start release",
        stopper.response(stop),
    )
    .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );
    let completed = client.response(compact).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    session.idle("main").await.unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let turn_ids: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::TurnStart(data) => Some(data.turn_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(turn_ids.len(), turns_before + 2);
    let b_turn_id = &turn_ids[turns_before];
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::ModelStart(data) if &data.turn_id == b_turn_id
        )),
        "stopped turn must end before model start"
    );
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::TurnEnd(data)
            if &data.turn_id == b_turn_id
                && matches!(data.outcome, dim_agent_types::TurnOutcome::Cancelled { .. })
    )));
    let c_turn_id = &turn_ids[turns_before + 1];
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::TurnEnd(data)
            if &data.turn_id == c_turn_id
                && matches!(data.outcome, dim_agent_types::TurnOutcome::Completed { .. })
    )));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_two_steers_stop_first_keeps_second_and_holds_queue() {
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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
    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let sub_b1 = uuid::Uuid::new_v4().to_string();
    let sub_b2 = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "steer",
                    "text": "first steer",
                    "submissionId": sub_b1,
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "steer",
                    "text": "tool:hold {}",
                    "submissionId": sub_b2,
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "queued C",
                    "submissionId": sub_c,
                }),
            )
            .await,
    );
    line.reached(line.timeline().committed()).await.unwrap();

    let stop_second_early = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b2}),
        )
        .await;
    assert_eq!(
        stop_second_early["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{stop_second_early}"
    );
    let stop_first = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b1}),
        )
        .await;
    assert_eq!(stop_first["result"]["stopped"], true, "{stop_first}");
    assert_eq!(
        stop_first["result"]["outcome"], "turnStopped",
        "{stop_first}"
    );

    gate.proceed.notify_one();
    let completed = client.response(compact).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    settled("B2 opens its turn and holds tool", tools.started()).await;

    let c_while_b2_runs = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    assert_eq!(
        c_while_b2_runs["result"]["state"], "queued",
        "queued C must stay held while B2 opens its turn: {c_while_b2_runs}"
    );

    tools.add_permits(1);
    session.idle("main").await.unwrap();
    let c_after = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    assert_eq!(c_after["result"]["state"], "released", "{c_after}");
    let starts = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, turns_before + 2);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn continuous_unrelated_queue_appends_do_not_starve_withdrawal() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let submission = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", tools.started()).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "B",
                    "submissionId": submission,
                }),
            )
            .await,
    );
    line.reached(line.timeline().committed()).await.unwrap();
    let mut gate = hold_publication(id, "main", "input/message");
    let queue = |i| {
        json!({
            "sessionId": id,
            "branchId": "main",
            "text": format!("Q{i}"),
            "mode": "queue",
        })
    };
    let _ = client.send("session.submit", queue(0)).await;
    settled("Q0 held", gate.arrived()).await;
    let baseline = line.timeline().committed();
    let seq = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "submissionId": submission}),
        )
        .await;
    settled("withdrawal commits while Q0 is still unpublished", async {
        while line.timeline().committed() <= baseline {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut next = hold_publication(id, "main", "input/message");
    let _ = client.send("session.submit", queue(1)).await;
    settled("Q1 committed", async {
        while line.timeline().committed() < baseline + 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    gate.release();
    settled("Q1 arrived", next.arrived()).await;
    next.release();
    let reply = settled(
        "withdrawal reply after unrelated appends",
        stopper.response(seq),
    )
    .await;
    assert_eq!(reply["result"]["stopped"], true, "{reply}");
    assert_eq!(reply["result"]["outcome"], "withdrawn", "{reply}");
    let events = branch_events(&session, "main", ..).await.unwrap();
    let first_withdraw = events
        .iter()
        .find(|event| matches!(event.kind, EventKind::InputWithdraw(_)))
        .expect("withdrawal written")
        .sequence;
    assert_eq!(
        first_withdraw,
        baseline + 1,
        "withdrawal must commit immediately without waiting for unrelated appends"
    );
    tools.add_permits(1);
    session.idle("main").await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_queue_reload_preserves_disarmed_steer_and_releases_queue() {
    use super::branch_context::{CompactionGate, launch_context};
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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
    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "steer",
                    "text": "disarmed before queue reload",
                    "submissionId": sub_b,
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "queued after queue reload",
                    "submissionId": sub_c,
                }),
            )
            .await,
    );
    line.reached(line.timeline().committed()).await.unwrap();
    let stopped = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");

    let queue_id = session
        .branch_diagnostics("main")
        .unwrap()
        .plugins
        .iter()
        .find(|part| part.name == "InputQueue")
        .unwrap()
        .id;
    settled(
        "InputQueue reloads alone",
        server.root().view(queue_id).unwrap().restart(),
    )
    .await
    .unwrap();

    gate.proceed.notify_one();
    let completed = client.response(compact).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    session.idle("main").await.unwrap();
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    assert_eq!(lookup["result"]["state"], "released", "{lookup}");
    let starts = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, turns_before + 1);
    server.shutdown();
    server.join().await.unwrap();
}

async fn unload_session(server: &RunningServer, id: &str) {
    settled("idle session unloads", async {
        while server.agent().unwrap().get_session(id).is_some() {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopen_withdrawal_before_release() {
    let store = super::deletion::Store::new();
    replay_withdrawal_before_release(store.config(), false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopen_withdrawal_before_release_stopped_before_consumption() {
    let store = super::deletion::Store::new();
    replay_withdrawal_before_release(store.config(), true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_reopen_withdrawal_before_release() {
    let store = super::deletion::Store::new();
    for stopped in [false, true] {
        replay_withdrawal_before_release(
            ServerConfig {
                session_postgres_url_file: Some(
                    std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
                        .unwrap()
                        .into(),
                ),
                ..store.config()
            },
            stopped,
        )
        .await;
    }
}

async fn replay_withdrawal_before_release(config: ServerConfig, stopped: bool) {
    use dim_agent_runtime::{Timeline, TimelineKey};
    use dim_agent_types::{
        InputAppliedData, InputConsumedData, InputMessageData, InputMode, InputWithdrawData,
        InterruptScope, ROOT_BRANCH_ID, StopInterruptData, TurnEndData, TurnOutcome, TurnStartData,
    };
    use dim_app_server::storage::SessionStore;

    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = super::deletion::session(&mut client).await;
    super::deletion::turn(&mut client, &id, "first").await;
    drop(client);
    unload_session(&server, &id).await;
    let timeline = Timeline::restore(
        Ctx::root().unwrap(),
        TimelineKey {
            session_id: id.clone(),
            branch_id: ROOT_BRANCH_ID.into(),
        },
        vec![],
        server.service::<SessionStore>().unwrap().timeline_store(),
    )
    .await
    .unwrap();
    let before = timeline.committed();
    let held = "RELEASED_AFTER_WITHDRAWAL";
    let input = timeline
        .append(
            EventKind::InputMessage(InputMessageData::text(held, Some(InputMode::Queue))).into(),
        )
        .unwrap();
    for kind in [
        EventKind::InputWithdraw(InputWithdrawData {
            input_id: input.id.clone(),
            reason: None,
            steer: None,
        }),
        EventKind::InputApplied(InputAppliedData {
            input_id: input.id.clone(),
            mode: Some(InputMode::Queue),
        }),
        EventKind::TurnStart(TurnStartData {
            turn_id: "released".into(),
        }),
        if stopped {
            EventKind::StopInterrupt(StopInterruptData {
                reason: "stop".into(),
                scope: InterruptScope::Turn,
            })
        } else {
            EventKind::InputConsumed(InputConsumedData {
                input_id: input.id.clone(),
            })
        },
        EventKind::TurnEnd(TurnEndData {
            turn_id: "released".into(),
            outcome: if stopped {
                TurnOutcome::Cancelled {
                    reason: "stop".into(),
                }
            } else {
                TurnOutcome::Completed {
                    reason: "done".into(),
                }
            },
        }),
    ] {
        timeline.append(kind.into()).unwrap();
    }
    dim_agent_runtime::core::close_timeline(&timeline)
        .await
        .unwrap();
    drop(timeline);

    let mut client = Client::new_version(&server, false, 3).await;
    let params = json!({"sessionId": id});
    let mut cases = vec![(id.clone(), 1, 3)];
    if !stopped {
        let offline = client.rpc("session.export", params.clone()).await;
        assert_ok(&offline);
        let imported = client
            .rpc(
                "session.import",
                json!({
                    "cwd": std::env::temp_dir(), "archive": offline["result"]["archive"]
                }),
            )
            .await;
        assert_ok(&imported);
        let copy = imported["result"]["sessionId"].as_str().unwrap();
        cases.push((copy.to_owned(), 1, 3));
    }
    assert_ok(&client.rpc("session.attach", params.clone()).await);
    let session = agent.get_session(&id).unwrap();
    settled("restored idle", session.idle(ROOT_BRANCH_ID))
        .await
        .unwrap();
    let events = branch_events(&session, ROOT_BRANCH_ID, ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::TurnStart(_)))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == input.id))
            .count(),
        usize::from(!stopped)
    );
    super::deletion::turn(&mut client, &id, "continue").await;
    let after = session.idle(ROOT_BRANCH_ID).await.unwrap();
    drop((client, session));
    unload_session(&server, &id).await;

    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", params).await);
    for (at, expected, turns) in [(before, 0, 2), (after, 1, 4)] {
        let fork = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&fork);
        cases.push((
            fork["result"]["sessionId"].as_str().unwrap().to_owned(),
            expected,
            turns,
        ));
    }
    for (sid, expected, turns) in cases {
        if sid != id {
            assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
            super::deletion::turn(&mut client, &sid, "continue copy").await;
        }
        let pending = client
            .rpc(
                "session.input.pending",
                json!({"sessionId":sid,"branchId":ROOT_BRANCH_ID}),
            )
            .await;
        assert_ok(&pending);
        assert!(pending["result"]["next"].is_null());
        for entry in pending["result"]["inputs"].as_array().unwrap() {
            assert_ne!(entry["inputId"], input.id);
            assert!(
                entry["user"].is_null() && entry["mode"] == "append",
                "{entry}"
            );
        }
        let export = client.rpc("session.export", json!({"sessionId":sid})).await;
        assert_ok(&export);
        let events: Vec<dim_agent_types::AgentEvent> =
            serde_json::from_value(export["result"]["archive"]["events"].clone()).unwrap();
        assert_eq!(events.iter().filter(|e| e.id == input.id).count(), expected);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::TurnStart(_)))
                .count(),
            turns
        );
        let followup = events
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::TurnStart(d) => Some(&d.turn_id),
                _ => None,
            })
            .unwrap();
        let outcome = events.iter().find_map(|e| match &e.kind {
            EventKind::TurnEnd(d) if &d.turn_id == followup => Some(&d.outcome),
            _ => None,
        });
        assert!(
            matches!(outcome, Some(TurnOutcome::Completed { .. })),
            "{sid}: {outcome:?}"
        );
        let messages = events
            .iter()
            .find_map(|e| match &e.kind {
                EventKind::ModelCall(d) if &d.turn_id == followup => Some(&d.request.messages),
                _ => None,
            })
            .expect("followup called the model");
        let sent = serde_json::to_string(messages).unwrap();
        assert_eq!(sent.matches(held).count(), expected, "{sid}");
        let controls: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::InputWithdraw(d) if d.input_id == input.id => Some("withdraw"),
                EventKind::InputApplied(d) if d.input_id == input.id => Some("applied"),
                EventKind::InputConsumed(d) if d.input_id == input.id => Some("consumed"),
                EventKind::InputDeleted(d) if d.input_id == input.id => Some("deleted"),
                _ => None,
            })
            .collect();
        assert_eq!(
            controls,
            ["withdraw", "applied", "consumed"].repeat(expected)
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn wait_committed_kind(line: &dim_agent_runtime::Line, from: u64, kind: &str) {
    settled(kind, async {
        loop {
            if line.timeline().committed() >= from {
                let query = line
                    .query(dim_agent_runtime::TimelineQuery {
                        scope: dim_agent_runtime::TimelineQueryScope::Branch,
                        from: Some(dim_agent_types::TimelinePosition {
                            branch_id: line.id().into(),
                            sequence: from,
                        }),
                        through: None,
                        include_publishing: true,
                        query: dim_agent_runtime::QuerySpec {
                            filter: Some(dim_agent_runtime::QueryFilter::Compare {
                                left: dim_agent_runtime::QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                comparison: dim_agent_runtime::QueryComparison::Eq,
                                right: dim_agent_runtime::QueryOperand::Value {
                                    value: json!(kind),
                                },
                            }),
                            select: dim_agent_runtime::QuerySelect::Events,
                            group_by: Vec::new(),
                            pick: None,
                            order_by: Vec::new(),
                        },
                        page: Some(dim_agent_runtime::QueryPage {
                            limit: std::num::NonZeroU64::MIN,
                            after: None,
                        }),
                    })
                    .await
                    .unwrap();
                let dim_agent_runtime::QueryOutput::Events { events } = query.result else {
                    unreachable!()
                };
                if !events.is_empty() {
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_end_after_stop_deletes_the_opening_input_once() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, mut client, session, child, held) = held_submission_branch(&store).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let id = session.id();
    let line = session.line(&child).unwrap();
    let branch = json!({"sessionId": id, "branchId": child});
    let b = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": child, "mode": "queue", "text": "B"}),
        )
        .await;
    assert_ok(&b);
    let input = b["result"]["event"]["id"].as_str().unwrap();
    line.reached(line.timeline().committed()).await.unwrap();
    let mut release = hold_publication(id, &child, "input/applied");
    held.release.notify_one();
    settled("B released", release.arrived()).await;
    let from = line.timeline().committed() + 1;
    let stop = stopper.send("session.stop", branch.clone()).await;
    wait_committed_kind(&line, from, "stop/interrupt").await;
    let end = client.send("session.branch_end", branch).await;
    wait_committed_kind(&line, from, "branch/end").await;
    release.release();
    assert_ok(&stopper.response(stop).await);
    assert_ok(&client.response(end).await);
    let events = dim_agent_runtime::testing::timeline_events(
        line.timeline(),
        dim_agent_runtime::TimelineQueryScope::Branch,
        ..,
    )
    .await
    .unwrap();
    let outcomes: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputDeleted(data) if data.input_id == input => Some("deleted"),
            EventKind::InputConsumed(data) if data.input_id == input => Some("consumed"),
            _ => None,
        })
        .collect();
    assert_eq!(outcomes, ["deleted"]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_stop_before_start_delivery_consumes_an_already_released_steer() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    line.reached(line.timeline().committed()).await.unwrap();
    let submission = uuid::Uuid::new_v4();
    let mut release = hold_publication(id, "main", "input/applied");
    let b = client
        .send(
            "session.submit",
            json!({
                "sessionId": id, "branchId": "main", "mode": "queue",
                "text": "B", "submissionId": submission,
            }),
        )
        .await;
    settled("B released", release.arrived()).await;
    let mut opening = hold_publication(id, "main", "turn/start");
    let from = line.timeline().committed() + 1;
    let c = client
        .send(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "mode": "steer", "text": "C"}),
        )
        .await;
    wait_committed_kind(&line, from, "input/message").await;
    release.release();
    settled("B opening", opening.arrived()).await;
    wait_committed_kind(&line, from, "input/applied").await;
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission}),
        )
        .await;
    wait_committed_kind(&line, from, "stop/interrupt").await;
    opening.release();
    let stopped = stopper.response(stop).await;
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    let b = client.response(b).await;
    let c = client.response(c).await;
    assert_ok(&b);
    assert_ok(&c);
    settled("cancelled turn", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let b = b["result"]["event"]["id"].as_str().unwrap();
    let c = c["result"]["event"]["id"].as_str().unwrap();
    let order: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputApplied(data) if data.input_id == b => Some("apply B"),
            EventKind::InputMessage(_) if event.id == c => Some("submit C"),
            EventKind::TurnStart(_) => Some("start"),
            EventKind::InputApplied(data) if data.input_id == c => Some("apply C"),
            EventKind::StopInterrupt(_) => Some("stop"),
            EventKind::InputConsumed(data) if data.input_id == b => Some("consume B"),
            EventKind::InputConsumed(data) if data.input_id == c => Some("consume C"),
            EventKind::TurnEnd(data) => {
                assert!(matches!(
                    data.outcome,
                    dim_agent_types::TurnOutcome::Cancelled { .. }
                ));
                Some("cancelled")
            }
            EventKind::ModelStart(_) | EventKind::ModelCall(_) => {
                panic!("unexpected model request")
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        [
            "apply B",
            "submit C",
            "start",
            "apply C",
            "stop",
            "consume B",
            "consume C",
            "cancelled"
        ]
    );
    assert_ok(&client.rpc("session.export", json!({"sessionId": id})).await);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_queued_during_unpublished_turn_end_withdraws_and_runs_followup() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let held = StoppingHoldTool::default();
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", held.entered.notified()).await;
    let queued_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "tool:hold {}",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&queued_b);
    let b_id = queued_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "followup C",
                "submissionId": sub_c,
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut end = hold_publication(id, "main", "turn/end");
    held.release.notify_one();
    settled("A turn/end held unpublished", end.arrived()).await;
    let through = line.timeline().committed();
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/withdraw").await;
    end.release();

    let reply = settled("stop B reply", stopper.response(stop)).await;
    assert_eq!(reply["result"]["stopped"], true, "{reply}");
    assert_eq!(reply["result"]["outcome"], "withdrawn", "{reply}");
    assert!(reply["result"]["sequence"].as_u64().is_some(), "{reply}");
    settled("session idle", session.idle("main")).await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputApplied(data) if data.input_id == b_id
        )),
        "withdrawing B must never be applied"
    );
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, 2, "only A and C should run");

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_queued_behind_pending_steer_during_unpublished_turn_end_withdraws() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let held = StoppingHoldTool::default();
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", held.entered.notified()).await;
    let turn_a = session.state("main").unwrap().turn_id.unwrap();
    let stop_a = client
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "turnId": turn_a}),
        )
        .await;
    settled("A stop/interrupt dispatched", async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            if let Some(interrupt) = events
                .iter()
                .find(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
            {
                line.reached(interrupt.sequence).await.unwrap();
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let steer_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "steer B",
            }),
        )
        .await;
    assert_ok(&steer_b);
    let b_id = steer_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sub_c = uuid::Uuid::new_v4().to_string();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "queued C",
                "submissionId": sub_c,
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut end = hold_publication(id, "main", "turn/end");
    held.release.notify_one();
    settled("A turn/end held unpublished", end.arrived()).await;
    let through = line.timeline().committed();
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_c}),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/withdraw").await;
    end.release();

    let reply = settled("stop C reply", stopper.response(stop)).await;
    assert_eq!(reply["result"]["stopped"], true, "{reply}");
    assert_eq!(reply["result"]["outcome"], "withdrawn", "{reply}");
    assert!(reply["result"]["sequence"].as_u64().is_some(), "{reply}");
    assert_ok(&settled("stop A reply", client.response(stop_a)).await);
    settled("session idle", session.idle("main")).await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputApplied(data) if data.input_id == c_id
        )),
        "withdrawing C must never be applied"
    );
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == c_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == b_id
    )));
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_queued_during_unpublished_compaction_withdraws_and_runs_followup() {
    withdraw_during_unpublished_compaction(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_withdraw_during_unpublished_compaction_withdraws_and_runs_followup() {
    withdraw_during_unpublished_compaction(false).await;
}

async fn withdraw_during_unpublished_compaction(by_submission: bool) {
    use super::branch_context::{CompactionGate, launch_context};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context(Some(gate.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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
    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    let queued_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "B",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&queued_b);
    let b_id = queued_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "C",
                "submissionId": sub_c,
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut hold = hold_publication(id, "main", "context/compaction");
    gate.proceed.notify_one();
    settled("compaction completion held unpublished", hold.arrived()).await;
    let through = line.timeline().committed();
    let (method, params) = if by_submission {
        (
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
    } else {
        (
            "session.input.withdraw",
            json!({"sessionId": id, "branchId": "main", "inputId": b_id}),
        )
    };
    let stop = stopper.send(method, params).await;
    wait_committed_kind(&line, through + 1, "input/withdraw").await;
    hold.release();

    let reply = settled("withdraw B reply", stopper.response(stop)).await;
    if by_submission {
        assert_eq!(reply["result"]["stopped"], true, "{reply}");
        assert_eq!(reply["result"]["outcome"], "withdrawn", "{reply}");
        assert!(reply["result"]["sequence"].as_u64().is_some(), "{reply}");
    } else {
        assert_eq!(reply["result"]["status"], "deleted", "{reply}");
    }
    let completed = settled("compaction reply", client.response(compact)).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    settled("session idle", session.idle("main")).await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputApplied(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, turns_before + 1);

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_queued_message_while_only_queued_entry_is_withdrawing_opens_turn() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let held = StoppingHoldTool::default();
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_d = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", held.entered.notified()).await;
    let queued_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "only queued B",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&queued_b);
    let b_id = queued_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut end = hold_publication(id, "main", "turn/end");
    held.release.notify_one();
    settled("A turn/end held unpublished", end.arrived()).await;
    let after_end = line.timeline().committed();
    let submit_d = client
        .send(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "new message D",
                "submissionId": sub_d,
            }),
        )
        .await;
    wait_committed_kind(&line, after_end + 1, "input/message").await;
    let after_d = line.timeline().committed();
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    wait_committed_kind(&line, after_d + 1, "input/withdraw").await;
    end.release();

    let d_reply = settled("D submit reply", client.response(submit_d)).await;
    assert_ok(&d_reply);
    let d_id = d_reply["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stop_reply = settled("stop B reply", stopper.response(stop)).await;
    assert_eq!(stop_reply["result"]["stopped"], true, "{stop_reply}");
    assert_eq!(stop_reply["result"]["outcome"], "withdrawn", "{stop_reply}");
    settled("session idle", session.idle("main")).await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputApplied(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == d_id
    )));
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, 2, "D must open a turn when only B was withdrawing");

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

enum DurabilityBoundary {
    UnloadReopen,
    BranchLoopReload,
    ServerRestartAfterCompaction,
    ServerRestartDuringCompaction,
}

async fn verify_stopped_unstarted_steer_survives(boundary: DurabilityBoundary) {
    use super::branch_context::{CompactionGate, launch_context_with_store};
    let store = super::deletion::Store::new();
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context_with_store(Some(gate.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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
    let models_before = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::ModelStart(_)))
        .count();

    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;

    let sub_b = uuid::Uuid::new_v4().to_string();
    let submitted_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "STOPPED_STEER_B_MUST_NOT_RUN",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&submitted_b);
    let b_id = submitted_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let stopped = settled(
        "stop steer B during compaction",
        client.rpc(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        ),
    )
    .await;
    assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert!(
        stopped["result"]["sequence"].as_u64().is_some(),
        "{stopped}"
    );
    let repeat = client
        .rpc(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    assert_eq!(
        repeat["result"],
        json!({"stopped": false, "outcome": "none"}),
        "{repeat}"
    );

    if !matches!(boundary, DurabilityBoundary::ServerRestartDuringCompaction) {
        gate.proceed.notify_one();
        let completed = settled("compaction completed", client.response(compact)).await;
        assert_eq!(completed["result"]["status"], "completed", "{completed}");
        settled("session idle before boundary", session.idle("main"))
            .await
            .unwrap();
    }

    let (server, mut client) = match boundary {
        DurabilityBoundary::UnloadReopen => {
            drop(line);
            drop(session);
            unload_session(&server, &id).await;
            assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
            (server, client)
        }
        DurabilityBoundary::BranchLoopReload => {
            let loop_id = session
                .branch_diagnostics("main")
                .unwrap()
                .plugins
                .iter()
                .find(|part| part.name == "Loop")
                .unwrap()
                .id;
            drop(line);
            drop(session);
            settled(
                "Loop capability reloads",
                server.root().view(loop_id).unwrap().restart(),
            )
            .await
            .unwrap();
            (server, client)
        }
        DurabilityBoundary::ServerRestartAfterCompaction
        | DurabilityBoundary::ServerRestartDuringCompaction => {
            drop(line);
            drop(session);
            drop(client);
            server.shutdown();
            server.join().await.unwrap();
            let restarted = launch_context_with_store(None, store.config()).await;
            let mut reconnected = Client::new_version(&restarted, false, 3).await;
            assert_ok(
                &reconnected
                    .rpc("session.attach", json!({"sessionId": id}))
                    .await,
            );
            (restarted, reconnected)
        }
    };

    let session = server.agent().unwrap().get_session(&id).unwrap();
    settled("idle after durability boundary", session.idle("main"))
        .await
        .unwrap();
    let events_after_reopen = branch_events(&session, "main", ..).await.unwrap();
    let turns_after_reopen = events_after_reopen
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let models_after_reopen = events_after_reopen
        .iter()
        .filter(|event| matches!(event.kind, EventKind::ModelStart(_)))
        .count();
    assert_eq!(
        turns_after_reopen, turns_before,
        "stopped steer B must not open a turn after reopen/reload/restart"
    );
    assert_eq!(
        models_after_reopen, models_before,
        "stopped steer B must not trigger a model request after reopen/reload/restart"
    );
    assert!(
        events_after_reopen.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputDeleted(data) if data.input_id == b_id
        )),
        "stopped steer B must record input/deleted"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "NORMAL_FOLLOWUP_AFTER_REOPEN",
                }),
            )
            .await,
    );
    settled("followup finishes", session.idle("main"))
        .await
        .unwrap();
    let events_final = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events_final.iter().any(|event| matches!(
            &event.kind,
            EventKind::InputConsumed(data) if data.input_id == b_id
        )),
        "deleted steer B must not be consumed by a later turn"
    );
    let last_prepare = events_final
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ContextPrepare(data) => Some(data),
            _ => None,
        })
        .expect("followup prepared a model request");
    let prepared_json = serde_json::to_string(&last_prepare.request).unwrap();
    assert!(prepared_json.contains("NORMAL_FOLLOWUP_AFTER_REOPEN"));
    assert!(
        !prepared_json.contains("STOPPED_STEER_B_MUST_NOT_RUN"),
        "later model request must not contain stopped steer B"
    );

    let exported = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&exported);
    let imported = client
        .rpc(
            "session.import",
            json!({
                "archive": exported["result"]["archive"],
                "cwd": std::env::temp_dir(),
            }),
        )
        .await;
    assert_ok(&imported);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_unstarted_steer_does_not_run_after_unload_and_reopen() {
    verify_stopped_unstarted_steer_survives(DurabilityBoundary::UnloadReopen).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_unstarted_steer_does_not_run_after_branch_reload() {
    verify_stopped_unstarted_steer_survives(DurabilityBoundary::BranchLoopReload).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_unstarted_steer_does_not_run_after_server_restart() {
    verify_stopped_unstarted_steer_survives(DurabilityBoundary::ServerRestartAfterCompaction).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_unstarted_steer_does_not_run_after_restart_during_compaction() {
    verify_stopped_unstarted_steer_survives(DurabilityBoundary::ServerRestartDuringCompaction)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_during_compaction_unblocks_a_queue_with_a_released_input() {
    use super::branch_context::{CompactionGate, launch_context_with_store};
    use dim_app_server::storage::timeline_testing::hold_publication;

    let gate = Arc::new(CompactionGate::default());
    let store = super::deletion::Store::new();
    let server = launch_context_with_store(Some(gate.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
    let session = session_with_history(&server, &mut client).await;
    let id = session.id();
    let line = session.line("main").unwrap();
    let branch = json!({"sessionId":id,"branchId":"main"});
    let input = |text: &str| json!({"sessionId":id,"branchId":"main","mode":"queue","text":text});
    let mut hold = hold_publication(id, "main", "input/message");
    let submit = client.send("session.submit", input("B")).await;
    settled("B pending", hold.arrived()).await;
    let through = line.timeline().committed();
    let compact = peer.send("session.context.compact", branch.clone()).await;
    wait_committed_kind(&line, through + 1, "context/compact").await;
    hold.release();
    let b = client.response(submit).await;
    assert_ok(&b);
    settled("manual compaction running", gate.ready.notified()).await;
    wait_committed_kind(&line, through + 1, "input/applied").await;
    let c = client.rpc("session.submit", input("C")).await;
    assert_ok(&c);
    line.reached(line.timeline().committed()).await.unwrap();
    assert_ok(&client.rpc("session.stop", branch).await);
    let result = peer.response(compact).await;
    assert_eq!(
        result["error"]["data"]["appError"], "compaction_cancelled",
        "{result}"
    );
    settled("queue after compaction", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let consumed: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputConsumed(data) if event.sequence > through => {
                Some(data.input_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        consumed,
        [
            b["result"]["event"]["id"].as_str().unwrap(),
            c["result"]["event"]["id"].as_str().unwrap()
        ]
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_during_unpublished_end_keeps_queued_turns_separate() {
    check_queued_turns_after_stop("turn/end", FollowUp::Queued).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_during_unpublished_release_keeps_queued_turns_separate() {
    check_queued_turns_after_stop("input/applied", FollowUp::Queued).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_during_unpublished_end_keeps_next_submission_withdrawable() {
    check_queued_turns_after_stop("turn/end", FollowUp::Withdraw).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_next_submission_keeps_queued_turns_separate() {
    check_queued_turns_after_stop("input/applied", FollowUp::AfterStop(&["C"])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_next_submissions_separates_each_queued_turn() {
    check_queued_turns_after_stop("input/applied", FollowUp::AfterStop(&["C", "D"])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_release_preserves_the_next_driving_input() {
    check_queued_turns_after_stop("turn/end", FollowUp::AfterStop(&["C"])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_opening_leaves_later_steer_for_its_own_turn() {
    check_queued_turns_after_stop("turn/end", FollowUp::Steer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_opening_allows_immediate_export() {
    check_queued_turns_after_stop("input/applied", FollowUp::AfterStop(&[])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submission_stop_before_opening_keeps_queued_turns_separate() {
    check_queued_turns_after_stop("turn/start", FollowUp::Queued).await;
}

enum FollowUp {
    Queued,
    Withdraw,
    AfterStop(&'static [&'static str]),
    Steer,
}

async fn check_queued_turns_after_stop(kind: &str, follow_up: FollowUp) {
    use dim_agent_types::TurnOutcome;
    use dim_app_server::storage::timeline_testing::hold_publication;
    let held = StoppingHoldTool::default();
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let mut inputs = std::collections::HashMap::new();
    let sub_b = uuid::Uuid::new_v4();
    let sub_c = uuid::Uuid::new_v4();
    for text in ["tool:hold {}", "B", "C", "D"] {
        if text == "C" && matches!(follow_up, FollowUp::AfterStop(_) | FollowUp::Steer) {
            break;
        }
        let submission = if text == "B" {
            sub_b
        } else if text == "C" {
            sub_c
        } else {
            uuid::Uuid::new_v4()
        };
        let queued = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id, "branchId": "main", "mode": "queue", "text": text,
                    "submissionId": submission.to_string(),
                }),
            )
            .await;
        assert_ok(&queued);
        if text == "tool:hold {}" {
            settled("A in tools", held.entered.notified()).await;
        } else {
            inputs.insert(
                queued["result"]["event"]["id"].as_str().unwrap().to_owned(),
                text,
            );
        }
    }
    line.reached(line.timeline().committed()).await.unwrap();
    let mut hold = hold_publication(id, "main", kind);
    held.release.notify_one();
    settled(kind, hold.arrived()).await;
    let mut submissions = Vec::new();
    if matches!(follow_up, FollowUp::Steer) {
        let mut steer = hold_publication(id, "main", "input/message");
        let through = line.timeline().committed();
        let submit = client
            .send(
                "session.submit",
                json!({"sessionId": id, "branchId": "main", "mode": "steer", "text": "C"}),
            )
            .await;
        wait_committed_kind(&line, through + 1, "input/message").await;
        hold.release();
        settled("steer before B opens", steer.arrived()).await;
        wait_committed_kind(&line, through + 1, "input/applied").await;
        submissions.push((submit, "C"));
        hold = steer;
    }
    let through = line.timeline().committed();
    let mut params = json!({"sessionId": id, "branchId": "main"});
    if kind == "turn/start" {
        params["submissionId"] = json!(sub_b);
    }
    let stop = peer.send("session.stop", params).await;
    wait_committed_kind(&line, through + 1, "stop/interrupt").await;
    if let FollowUp::AfterStop(texts) = follow_up {
        for &text in texts {
            let through = line.timeline().committed();
            let submit = client
                .send(
                    "session.submit",
                    json!({"sessionId": id, "branchId": "main", "mode": "queue", "text": text}),
                )
                .await;
            wait_committed_kind(&line, through + 1, "input/message").await;
            submissions.push((submit, text));
        }
        hold.release();
    } else if matches!(follow_up, FollowUp::Withdraw) {
        let mut opening = hold_publication(id, "main", "turn/start");
        hold.release();
        settled("B opening", opening.arrived()).await;
        let through = line.timeline().committed();
        let cancel = client
            .send(
                "session.stop",
                json!({
                    "sessionId": id, "branchId": "main", "submissionId": sub_c.to_string(),
                }),
            )
            .await;
        wait_committed_kind(&line, through + 1, "input/withdraw").await;
        opening.release();
        let reply = settled("withdraw C", client.response(cancel)).await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["outcome"], "withdrawn");
    } else {
        hold.release();
    }
    for (submit, text) in submissions {
        let queued = client.response(submit).await;
        assert_ok(&queued);
        inputs.insert(
            queued["result"]["event"]["id"].as_str().unwrap().to_owned(),
            text,
        );
    }
    if kind == "turn/start" {
        let stopped = settled("submission stop", peer.response(stop)).await;
        assert_ok(&stopped);
        assert_eq!(stopped["result"]["stopped"], true);
        assert_eq!(stopped["result"]["outcome"], "turnStopped");
    } else {
        assert_ok(&settled("ordinary stop", peer.response(stop)).await);
    }
    settled("queued turns", session.idle("main")).await.unwrap();
    if matches!(follow_up, FollowUp::AfterStop([])) {
        assert_ok(&client.rpc("session.export", json!({"sessionId":id})).await);
    }
    let events = branch_events(&session, "main", ..).await.unwrap();
    let mut ended = 0;
    let mut releases = Vec::new();
    let mut consumed = Vec::new();
    let mut turns = Vec::new();
    let mut consumption_turns = Vec::new();
    for event in &events {
        match &event.kind {
            EventKind::TurnStart(data) => turns.push(&data.turn_id),
            EventKind::TurnEnd(data) => {
                if ended == 1 {
                    if kind == "turn/end" && !matches!(follow_up, FollowUp::Steer) {
                        assert!(matches!(data.outcome, TurnOutcome::Completed { .. }));
                    } else {
                        assert!(matches!(data.outcome, TurnOutcome::Cancelled { .. }));
                    }
                }
                ended += 1;
            }
            EventKind::InputConsumed(data) => {
                if let Some(&text) = inputs.get(&data.input_id) {
                    consumed.push(text);
                    assert_eq!(turns.len(), ended + 1);
                    consumption_turns.push(turns[ended]);
                }
            }
            EventKind::InputApplied(data) => {
                if let Some(&text) = inputs.get(&data.input_id) {
                    releases.push((text, ended));
                }
            }
            _ => {}
        }
    }
    assert_eq!(consumption_turns, &turns[1..], "{consumed:?}");
    if matches!(follow_up, FollowUp::Withdraw) {
        assert_eq!(releases, [("B", 1), ("D", 2)]);
        assert_eq!(consumed, ["B", "D"]);
        assert_eq!(ended, 3);
    } else if let FollowUp::AfterStop(texts) = follow_up {
        assert_eq!(consumed, [&["B"][..], texts].concat());
        assert_eq!(ended, 2 + texts.len());
    } else if matches!(follow_up, FollowUp::Steer) {
        assert_eq!(consumed, ["B", "C"]);
        assert_eq!(ended, 3);
    } else {
        assert_eq!(releases, [("B", 1), ("C", 2), ("D", 3)]);
        assert_eq!(consumed, ["B", "C", "D"]);
        assert_eq!(ended, 4);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_stop_before_submission_delete_releases_queued_followup() {
    use super::branch_context::{CompactionGate, launch_context_with_store};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context_with_store(Some(gate.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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

    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;

    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    let submitted_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "B",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&submitted_b);
    let b_id = submitted_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "C",
                "submissionId": sub_c,
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut hold = hold_publication(&id, "main", "context/compaction");
    gate.proceed.notify_one();
    settled("compaction completion held unpublished", hold.arrived()).await;
    let through = line.timeline().committed();
    let ordinary = peer
        .send("session.stop", json!({"sessionId": id, "branchId": "main"}))
        .await;
    wait_committed_kind(&line, through + 1, "stop/interrupt").await;
    let mut deletion = hold_publication(&id, "main", "input/deleted");
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/deleted").await;
    hold.release();
    settled("deletion held unpublished", deletion.arrived()).await;
    line.reached(through).await.unwrap();
    deletion.release();

    let stopped = settled("stop B reply", stopper.response(stop)).await;
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    assert_ok(&settled("ordinary stop reply", peer.response(ordinary)).await);
    assert_ok(&settled("compaction reply", client.response(compact)).await);
    settled("session idle after C", session.idle("main"))
        .await
        .unwrap();

    let queued_d = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "D",
            }),
        )
        .await;
    assert_ok(&queued_d);
    let d_id = queued_d["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    settled("session idle after D", session.idle("main"))
        .await
        .unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let lookup_b = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_b, "acrossBranches": true}),
        )
        .await;
    let lookup_c = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    let retry = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "submissionId": sub_b,
                "acrossBranches": true,
                "requireDefault": true,
                "text": "B",
            }),
        )
        .await;
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == d_id
    )));
    assert_eq!(starts - turns_before, 2, "C and D must both open turns");
    assert_eq!(lookup_b["result"]["state"], "released", "{lookup_b}");
    assert_eq!(lookup_c["result"]["state"], "released", "{lookup_c}");
    assert_eq!(retry["result"]["inserted"], false, "{retry}");
    assert_eq!(retry["result"]["state"], "released", "{retry}");

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, &id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_withdraw_during_submission_delete_withdraws_and_runs_followup() {
    use super::branch_context::{CompactionGate, launch_context_with_store};
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let gate = Arc::new(CompactionGate::default());
    let server = launch_context_with_store(Some(gate.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut peer = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "model": {"provider": "mock", "modelId": "initial"},
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    for _ in 0..3 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": id,
                        "branchId": "main",
                        "mode": "queue",
                        "text": "hello ".repeat(160),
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

    let compact = client
        .send(
            "session.context.compact",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;

    let sub_b = uuid::Uuid::new_v4().to_string();
    let sub_c = uuid::Uuid::new_v4().to_string();
    let submitted_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "B",
                "submissionId": sub_b,
            }),
        )
        .await;
    assert_ok(&submitted_b);
    let b_id = submitted_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "C",
                "submissionId": sub_c,
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut hold = hold_publication(&id, "main", "context/compaction");
    gate.proceed.notify_one();
    settled("compaction completion held unpublished", hold.arrived()).await;
    let through = line.timeline().committed();
    let mut deletion = hold_publication(&id, "main", "input/deleted");
    let stop = stopper
        .send(
            "session.stop",
            json!({"sessionId": id, "branchId": "main", "submissionId": sub_b}),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/deleted").await;
    hold.release();
    settled("deletion held unpublished", deletion.arrived()).await;
    line.reached(through).await.unwrap();

    let at = line.timeline().committed();
    let withdrawal = peer
        .send(
            "session.input.withdraw",
            json!({"sessionId": id, "branchId": "main", "inputId": c_id}),
        )
        .await;
    wait_committed_kind(&line, at + 1, "input/withdraw").await;
    deletion.release();

    let stopped = settled("stop B reply", stopper.response(stop)).await;
    assert_eq!(stopped["result"]["outcome"], "turnStopped", "{stopped}");
    let withdrawn = settled("withdraw C reply", peer.response(withdrawal)).await;
    assert_eq!(withdrawn["result"]["status"], "deleted", "{withdrawn}");
    assert_ok(&settled("compaction reply", client.response(compact)).await);
    settled("session idle before D", session.idle("main"))
        .await
        .unwrap();

    let queued_d = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "D",
            }),
        )
        .await;
    assert_ok(&queued_d);
    let d_id = queued_d["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    settled("session idle after D", session.idle("main"))
        .await
        .unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    let lookup_b = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_b, "acrossBranches": true}),
        )
        .await;
    let lookup_c = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "submissionId": sub_c, "acrossBranches": true}),
        )
        .await;
    let retry = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "submissionId": sub_b,
                "acrossBranches": true,
                "requireDefault": true,
                "text": "B",
            }),
        )
        .await;
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == b_id
    )));
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputApplied(data) if data.input_id == c_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == c_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == d_id
    )));
    assert_eq!(starts - turns_before, 1, "only D should open a turn");
    assert_eq!(lookup_b["result"]["state"], "released", "{lookup_b}");
    assert_eq!(lookup_c["result"]["state"], "deleted", "{lookup_c}");
    assert_eq!(retry["result"]["inserted"], false, "{retry}");
    assert_eq!(retry["result"]["state"], "released", "{retry}");

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, &id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_withdraw_during_unpublished_turn_end_withdraws_and_runs_followup() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let held = StoppingHoldTool::default();
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(held.clone()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut withdrawer = Client::new_version(&server, false, 3).await;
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
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id,
                    "branchId": "main",
                    "mode": "queue",
                    "text": "tool:hold {}",
                }),
            )
            .await,
    );
    settled("A in tools", held.entered.notified()).await;
    let queued_b = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "B",
            }),
        )
        .await;
    assert_ok(&queued_b);
    let b_id = queued_b["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queued_c = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "followup C",
            }),
        )
        .await;
    assert_ok(&queued_c);
    let c_id = queued_c["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    line.reached(line.timeline().committed()).await.unwrap();

    let mut end = hold_publication(&id, "main", "turn/end");
    held.release.notify_one();
    settled("A turn/end held unpublished", end.arrived()).await;
    let through = line.timeline().committed();
    let withdraw = withdrawer
        .send(
            "session.input.withdraw",
            json!({
                "sessionId": id,
                "branchId": "main",
                "inputId": b_id,
            }),
        )
        .await;
    wait_committed_kind(&line, through + 1, "input/withdraw").await;
    end.release();

    let reply = settled("withdraw B reply", withdrawer.response(withdraw)).await;
    assert_eq!(reply["result"]["status"], "deleted", "{reply}");
    settled("session idle", session.idle("main")).await.unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputApplied(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));
    let starts = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
        .count();
    assert_eq!(starts, 2, "only A and C should run");

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, &id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_withdraw_before_input_dispatch_withdraws_without_applying() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut withdrawer = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    let before = line.timeline().committed();

    let mut message_hold = hold_publication(&id, "main", "input/message");
    let submit_b = client
        .send(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "steer",
                "text": "B",
            }),
        )
        .await;
    settled("input/message held unpublished", message_hold.arrived()).await;
    let (b_id, b_seq) = {
        let query = line
            .query(dim_agent_runtime::TimelineQuery {
                scope: dim_agent_runtime::TimelineQueryScope::Branch,
                from: Some(dim_agent_types::TimelinePosition {
                    branch_id: "main".into(),
                    sequence: before + 1,
                }),
                through: None,
                include_publishing: true,
                query: dim_agent_runtime::QuerySpec {
                    filter: Some(dim_agent_runtime::QueryFilter::Compare {
                        left: dim_agent_runtime::QueryOperand::Field {
                            path: "kind".into(),
                        },
                        comparison: dim_agent_runtime::QueryComparison::Eq,
                        right: dim_agent_runtime::QueryOperand::Value {
                            value: json!("input/message"),
                        },
                    }),
                    select: dim_agent_runtime::QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(dim_agent_runtime::QueryPage {
                    limit: std::num::NonZeroU64::MIN,
                    after: None,
                }),
            })
            .await
            .unwrap();
        let dim_agent_runtime::QueryOutput::Events { events } = query.result else {
            unreachable!()
        };
        let event = events[0].event.as_ref();
        (event.id.clone(), event.sequence)
    };
    let withdraw = withdrawer
        .send(
            "session.input.withdraw",
            json!({
                "sessionId": id,
                "branchId": "main",
                "inputId": b_id,
            }),
        )
        .await;
    wait_committed_kind(&line, b_seq + 1, "input/withdraw").await;
    message_hold.release();

    assert_ok(&settled("submit B reply", client.response(submit_b)).await);
    let reply = settled("withdraw B reply", withdrawer.response(withdraw)).await;
    assert_eq!(reply["result"]["status"], "deleted", "{reply}");
    settled("session idle after withdraw", session.idle("main"))
        .await
        .unwrap();

    let events_after_withdraw = branch_events(&session, "main", ..).await.unwrap();
    assert!(!events_after_withdraw.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputApplied(data) if data.input_id == b_id
    )));
    assert!(events_after_withdraw.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputDeleted(data) if data.input_id == b_id
    )));
    assert_eq!(
        events_after_withdraw
            .iter()
            .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
            .count(),
        0,
        "withdrawn B must not open a turn"
    );

    let followup = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": id,
                "branchId": "main",
                "mode": "queue",
                "text": "followup C",
            }),
        )
        .await;
    assert_ok(&followup);
    let c_id = followup["result"]["event"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    settled("session idle after C", session.idle("main"))
        .await
        .unwrap();

    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == c_id
    )));
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        EventKind::InputConsumed(data) if data.input_id == b_id
    )));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::TurnStart(_)))
            .count(),
        1,
        "followup C should run normally"
    );

    let export = client.rpc("session.export", json!({"sessionId": id})).await;
    assert_ok(&export);
    drop(line);
    drop(session);
    unload_session(&server, &id).await;
    let attached = settled(
        "reattach after unload",
        client.rpc("session.attach", json!({"sessionId": id})),
    )
    .await;
    assert_ok(&attached);
    server.shutdown();
    server.join().await.unwrap();
}
