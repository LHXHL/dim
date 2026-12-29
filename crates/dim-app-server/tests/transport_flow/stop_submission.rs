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
