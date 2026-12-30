use super::*;
use dim_agent_capabilities::{
    context::methods::ContextMethodsPlugin,
    context::model::window_facts,
    defaults::adapters::{DefaultPrepareModelPlugin, EchoModel},
    history::HistoryRenderer,
    host::{
        CompactionInput, CompactionStrategy, CompactionStrategyHost, ContextModel,
        ContextModelHost, IdentityContext, LoadPrompt, ModelHost, PrepareContextHost,
        ResolveContextModel, StrategyDiagnostics, StrategyOutcome,
    },
};
use dim_agent_runtime::{ConfigureUpdate, PromptSourceTarget};
use dim_agent_types::{
    CompactionStrategyRecord, JsonObject, ModelSelection, PromptChange, PromptDelivery,
    PromptEntry, PromptScope,
};

struct Window(Option<Arc<CompactionGate>>);
impl ResolveContextModel for Window {
    fn resolve(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        Box::pin(async move {
            if let Some(gate) = &self.0
                && gate.hold_resolution.swap(false, Ordering::SeqCst)
            {
                gate.ready.notify_one();
                cancel.cancelled().await;
                return Err(dim_agent_capabilities::host::HostError::Cancelled(
                    "stopped".into(),
                ));
            }
            Ok(window_facts(16_000, 200., &request))
        })
    }
}

#[derive(Default)]
pub(super) struct CompactionGate {
    pub(super) model: Option<Arc<dyn ModelDriver>>,
    pub hold_resolution: AtomicBool,
    pub(super) tools: Option<super::collaboration::GateTools>,
    pub ready: tokio::sync::Notify,
    pub proceed: tokio::sync::Notify,
}

struct KeepsHistory(Option<Arc<CompactionGate>>);
impl CompactionStrategy for KeepsHistory {
    fn name(&self) -> &str {
        "keeps-history"
    }
    fn replacement_size(&self, _: &dyn ContextModel, _: f64) -> f64 {
        0.
    }
    fn compact(
        &self,
        input: CompactionInput,
        cancelled: CancellationToken,
    ) -> HostFuture<'_, StrategyOutcome> {
        Box::pin(async move {
            if let Some(gate) = &self.0 {
                gate.ready.notify_one();
                tokio::select! {
                    _ = cancelled.cancelled() => {
                        return Err(dim_agent_capabilities::host::HostError::Cancelled("stopped".into()));
                    }
                    _ = gate.proceed.notified() => {}
                }
                return Ok(StrategyOutcome::Completed {
                    retain_from: input.cut().unwrap().retain_from.clone(),
                    replacement: vec![dim_agent_capabilities::history::summary_message("short")],
                    diagnostics: StrategyDiagnostics {
                        model_call_count: 0,
                        model_usage: None,
                        record: CompactionStrategyRecord {
                            kind: "summary".into(),
                            details: JsonObject::new(),
                        },
                    },
                });
            }
            Ok(StrategyOutcome::Skipped {
                reason: "the fixture keeps every entry".into(),
                diagnostics: StrategyDiagnostics {
                    model_call_count: 0,
                    model_usage: None,
                    record: CompactionStrategyRecord {
                        kind: "keeps-history".into(),
                        details: JsonObject::new(),
                    },
                },
            })
        })
    }
}

struct InitialSource;
impl LoadPrompt for InitialSource {
    fn load(
        &self,
        target: PromptSourceTarget,
        _: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            Ok(Some(PromptEntry {
                source: target.source,
                version: "1".into(),
                body: "initial rules".into(),
                scope: target.scope,
                delivery: PromptDelivery::System,
                order: 0,
            }))
        })
    }
}

fn initial_configuration() -> ConfigureUpdate {
    ConfigureUpdate {
        sources: vec![PromptSourceTarget {
            source: "rules".into(),
            scope: PromptScope::Branch {
                timeline: "main".into(),
            },
        }],
        model: Some(ModelSelection {
            provider_id: "mock".into(),
            model_id: "initial".into(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        }),
    }
}

fn context_without_tools(
    initial: Option<ConfigureUpdate>,
    gate: Option<Arc<CompactionGate>>,
) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    let model = gate
        .as_ref()
        .and_then(|g| g.model.clone())
        .unwrap_or_else(|| Arc::new(EchoModel));
    defaults::install_with_prompt(&mut builder, Arc::new(InitialSource), initial);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model)))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(Window(
            gate.clone(),
        ))))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(
            KeepsHistory(gate),
        )))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        )
        .require_feature(
            Feature::new("ContextMethods").session("ContextMethods", |names| {
                Ok(Box::new(ContextMethodsPlugin::new(names)?))
            }),
        );
    builder
}

fn context_builder(
    initial: Option<ConfigureUpdate>,
    gate: Option<Arc<CompactionGate>>,
) -> AgentBuilder {
    let tools: Arc<dyn ToolDriver> = match gate.as_ref().and_then(|gate| gate.tools.clone()) {
        Some(tools) => Arc::new(tools),
        None => Arc::new(MockTools),
    };
    let mut builder = context_without_tools(initial, gate);
    defaults::tool_host(&mut builder, tools);
    builder
}

pub(super) async fn launch_context_with_store(
    gate: Option<Arc<CompactionGate>>,
    mut config: ServerConfig,
) -> RunningServer {
    use std::os::unix::fs::PermissionsExt;
    let builder = context_builder(Some(initial_configuration()), gate);
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-server-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("a socket directory under /tmp");
    if config.unix_path.is_none() {
        config.unix_path = Some(socket_dir.path().join("server.sock"));
    }
    let server = serve(builder, config).await.unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    server
}

pub(super) async fn launch_context(gate: Option<Arc<CompactionGate>>) -> RunningServer {
    let persistent = gate.is_some();
    let mut builder = context_builder(Some(initial_configuration()), gate);
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-server-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("a socket directory under /tmp");
    let server = serve(
        builder,
        ServerConfig {
            database_path: persistent.then(|| socket_dir.path().join("temporary.sqlite")),
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..ServerConfig::default()
        },
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    server
}

async fn create_session(client: &mut Client) -> String {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["branch"],
                "permissionPolicy": {"allowedTools": ["branch"]},
                "model": {"provider": "mock", "modelId": "initial"}
            }),
        )
        .await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

async fn configure_main(session: &dim_agent_runtime::Session, model: &str) {
    session
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(ModelSelection {
                provider_id: "mock".into(),
                model_id: model.into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn settle(client: &mut Client, session: &str, branch: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":branch,"text":"one turn"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session,"branchId":branch}),
            )
            .await,
    );
}

async fn open_line(client: &mut Client, session: &str) -> String {
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":"main","at":0,"prompt":"work on the line"}),
        )
        .await;
    assert_ok(&opened);
    opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn model_of(client: &mut Client, session: &str, branch: &str) -> Value {
    let reply = client
        .rpc(
            "session.model.get",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["configuration"].clone()
}

fn adopted_system(history: &[Arc<dim_agent_types::AgentEvent>]) -> Vec<&PromptEntry> {
    history
        .iter()
        .flat_map(|event| match &event.kind {
            EventKind::PromptChanged(data) => data.changes.as_slice(),
            _ => &[],
        })
        .filter_map(|change| match change {
            PromptChange::Set { entry } if entry.delivery == PromptDelivery::System => Some(entry),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_preserves_a_later_turn_and_releases_the_queue_on_a_match() {
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let home = tempfile::tempdir().unwrap();
    let (server, agent) = launch_with_agent(
        Arc::new(tools.clone()),
        ServerConfig {
            database_path: Some(home.path().join("temporary.sqlite")),
            ..Default::default()
        },
    )
    .await;
    let mut first = Client::new_version(&server, false, 3).await;
    let mut second = Client::new_version(&server, false, 3).await;
    assert!(
        first
            .features
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "session.stop.turnId")
    );
    for named in [false, true] {
        let created = first
            .rpc(
                "session.create",
                json!({
                    "cwd":std::env::temp_dir(),"tools":["branch","hold"],
                    "permissionPolicy":{"allowedTools":["branch","hold"]}
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = agent.get_session(id).unwrap();
        let branch = json!({"sessionId":id,"branchId":"main"});
        assert_ok(&first.rpc("session.attach", json!({"sessionId":id})).await);
        let input =
            |text: &str| json!({"sessionId":id,"branchId":"main","text":text,"mode":"queue"});
        assert_ok(&first.rpc("session.submit", input("tool:hold {}")).await);
        settled("first tool", tools.started()).await;
        let old = session.state("main").unwrap().turn_id.unwrap();
        assert_ok(&second.rpc("session.submit", input("tool:hold {}")).await);
        tools.add_permits(1);
        settled("second tool", tools.started()).await;
        let current = session.state("main").unwrap().turn_id.unwrap();
        assert_ne!(old, current);
        assert_ok(&second.rpc("session.submit", input("after stop")).await);
        let mut stop = branch.clone();
        if named {
            let other_line = open_line(&mut first, id).await;
            let wrong_branch = first
                .rpc(
                    "session.stop",
                    json!({"sessionId":id,"branchId":other_line,"turnId":current}),
                )
                .await;
            assert_eq!(
                wrong_branch["result"],
                json!({"stopped":false}),
                "{wrong_branch}"
            );
            let before = session.sequence("main").unwrap();
            for stale in [json!(old), json!("unknown")] {
                stop["turnId"] = stale;
                let reply = first.rpc("session.stop", stop.clone()).await;
                assert_eq!(reply["result"], json!({"stopped":false}), "{reply}");
            }
            assert_eq!(session.sequence("main").unwrap(), before);
            assert_eq!(
                session.state("main").unwrap().turn_id.as_deref(),
                Some(current.as_str())
            );
            stop["turnId"] = json!(current);
            stop["reason"] = json!("stop this turn");
        }
        let reply = if named {
            let mut held = dim_app_server::storage::timeline_testing::hold_publication(
                id,
                "main",
                "stop/interrupt",
            );
            let call = first.send("session.stop", stop.clone()).await;
            tokio::time::timeout(Duration::from_secs(10), held.arrived())
                .await
                .unwrap();
            let duplicate = second.rpc("session.stop", stop).await;
            assert_eq!(duplicate["result"], json!({"stopped":false}), "{duplicate}");
            held.release();
            first.response(call).await
        } else {
            first.rpc("session.stop", stop).await
        };
        let seq = reply["result"]["sequence"].as_u64().unwrap();
        let notices: Vec<_> = first
            .notices
            .iter()
            .filter(|n| {
                n["method"] == "session.event"
                    && n["params"]["sessionId"] == id
                    && n["params"]["branchId"] == "main"
            })
            .map(|n| &n["params"]["event"])
            .filter(|e| {
                (e["type"] == "stop" && e["name"] == "interrupt")
                    || (e["type"] == "turn"
                        && e["name"] == "end"
                        && e["data"]["turn_id"] == current)
            })
            .collect();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0]["name"], "interrupt");
        assert_eq!(notices[1]["name"], "end");
        assert!(
            notices[0]["sequence"].as_u64().unwrap() < notices[1]["sequence"].as_u64().unwrap()
        );
        let expected = if named {
            json!({"stopped":true,"sequence":seq})
        } else {
            json!({"sequence":seq})
        };
        assert_eq!(reply["result"], expected);
        assert_ok(&second.rpc("session.idle", branch).await);
        let events = chain_events(&session, "main", ..).await.unwrap();
        let stops = events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
            .count();
        assert_eq!(stops, 1);
        let ends: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::TurnEnd(data) => Some((e.sequence, data)),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 3);
        assert_eq!(ends[1].1.turn_id, current);
        assert!(ends[1].0 <= seq);
        assert!(
            matches!(&ends[1].1.outcome, dim_agent_types::TurnOutcome::Cancelled { reason }
            if reason == if named {"stop this turn"} else {"User interrupted the run."})
        );
        assert!(matches!(
            ends[2].1.outcome,
            dim_agent_types::TurnOutcome::Completed { .. }
        ));
        assert_ok(&second.rpc("session.close", json!({"sessionId":id})).await);
        let closed = first
            .rpc(
                "session.stop",
                json!({"sessionId":id,"branchId":"main","turnId":current}),
            )
            .await;
        assert_eq!(
            closed["error"]["data"]["appError"], "session_closed",
            "{closed}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_stop_finishes_without_cancelling_or_waiting_for_manual_compaction() {
    for running in [false, true] {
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
                    "cwd":std::env::temp_dir(),"tools":["hold"],
                    "permissionPolicy":{"allowedTools":["hold"]},
                    "model":{"provider":"mock","modelId":"initial"}
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = server.agent().unwrap().get_session(id).unwrap();
        let branch = json!({"sessionId":id,"branchId":"main"});
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        let input =
            |text: &str| json!({"sessionId":id,"branchId":"main","text":text,"mode":"queue"});
        for _ in 0..3 {
            assert_ok(
                &client
                    .rpc("session.submit", input(&"hello ".repeat(160)))
                    .await,
            );
            assert_ok(&client.rpc("session.idle", branch.clone()).await);
        }
        assert_ok(&client.rpc("session.submit", input("tool:hold {}")).await);
        settled("tool before compaction", tools.started()).await;
        let turn = session.state("main").unwrap().turn_id.unwrap();
        let compact = client.send("session.context.compact", branch.clone()).await;
        loop {
            let notice = client.notice("session.event").await;
            let event = &notice["params"]["event"];
            if event["type"] == "context" && event["name"] == "compact" {
                break;
            }
        }
        if running {
            tools.add_permits(1);
            settled("compaction in the turn", gate.ready.notified()).await;
        }
        assert_ok(&client.rpc("session.submit", input("next")).await);
        let stopped = tokio::time::timeout(
            Duration::from_secs(10),
            client.rpc("session.stop", json!({"sessionId":id,"turnId":turn})),
        )
        .await
        .expect("the turn must settle before manual compaction is released");
        assert_eq!(stopped["result"]["stopped"], true, "{stopped}");
        if !running {
            settled("compaction after the turn", gate.ready.notified()).await;
        }
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::TurnEnd(data)
            if data.turn_id == turn
                && matches!(data.outcome, dim_agent_types::TurnOutcome::Cancelled {..})))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::TurnStart(_)))
                .count(),
            4
        );
        gate.proceed.notify_one();
        let result = client.response(compact).await;
        assert_eq!(result["result"]["status"], "completed", "{result}");
        assert_ok(&client.rpc("session.idle", branch).await);
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::TurnStart(_)))
                .count(),
            5
        );
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_cut_at_zero_answers_context_usage_and_compacts() {
    let server = launch_context(None).await;
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = create_session(&mut client).await;
    let session = agent.get_session(&sid).unwrap();
    configure_main(&session, "parent").await;
    settle(&mut client, &sid, "main").await;
    let line = open_line(&mut client, &sid).await;
    configure_main(&session, "later").await;
    settle(&mut client, &sid, &line).await;
    let model = model_of(&mut client, &sid, &line).await;
    assert_eq!(model["model"]["modelId"], "initial", "{model}");
    let history = chain_events(&session, &line, ..).await.unwrap();
    let systems = adopted_system(&history);
    assert!(
        systems
            .iter()
            .any(|entry| entry.source == "rules" && entry.body == "initial rules"),
        "the line adopts the Session's System source on its own Timeline: {systems:?}"
    );
    let usage = client
        .rpc(
            "session.context.usage",
            json!({"sessionId":sid,"branchId":line}),
        )
        .await;
    assert_ok(&usage);
    assert_eq!(usage["result"]["contextWindow"], 16_000.0, "{usage}");
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":line}),
        )
        .await;
    assert_ok(&compact);
    assert_eq!(compact["result"]["status"], "skipped", "{compact}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_usage_tells_an_absent_line_from_an_ended_one() {
    let server = launch_context(None).await;
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = create_session(&mut client).await;
    let session = agent.get_session(&sid).unwrap();
    let unknown = client
        .rpc(
            "session.context.usage",
            json!({"sessionId": sid, "branchId": "no-such-line"}),
        )
        .await;
    assert_eq!(
        unknown["error"]["data"]["appError"], "session_invalid_input",
        "{unknown}"
    );
    let line = open_line(&mut client, &sid).await;
    session.idle(&line).await.unwrap();
    let ended = client
        .rpc(
            "session.branch_end",
            json!({"sessionId": sid, "branchId": line}),
        )
        .await;
    assert_ok(&ended);
    for params in [
        json!({"sessionId":sid,"branchId":line}),
        json!({"sessionId":sid,"branchId":line,"turnId":"gone"}),
    ] {
        let stop = client.rpc("session.stop", params).await;
        assert_eq!(stop["error"]["data"]["appError"], "branch_ended", "{stop}");
    }
    let usage = client
        .rpc(
            "session.context.usage",
            json!({"sessionId": sid, "branchId": line}),
        )
        .await;
    assert_eq!(
        usage["error"]["data"]["appError"], "branch_ended",
        "{usage}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_line_without_configuration_adopts_it_on_resume() {
    let directory = std::env::temp_dir().join(format!("dim-at-zero-{}", uuid::Uuid::new_v4()));
    let config = ServerConfig {
        database_path: Some(directory.join("dimcode.sqlite")),
        ..Default::default()
    };
    let server = serve(context_builder(None, None), config.clone())
        .await
        .unwrap();
    let mut client = Client::new_version(&server, true, 3).await;
    let sid = create_session(&mut client).await;
    let line = open_line(&mut client, &sid).await;
    settle(&mut client, &sid, &line).await;
    let before = model_of(&mut client, &sid, &line).await;
    assert!(
        before.is_null(),
        "the stored line has no configuration: {before}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = serve(context_builder(Some(initial_configuration()), None), config)
        .await
        .unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, true, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let session = agent.get_session(&sid).unwrap();
    settle(&mut client, &sid, &line).await;
    let model = model_of(&mut client, &sid, &line).await;
    assert_eq!(model["model"]["modelId"], "initial", "{model}");
    let history = chain_events(&session, &line, ..).await.unwrap();
    let systems = adopted_system(&history);
    assert!(
        systems
            .iter()
            .any(|entry| entry.source == "rules" && entry.body == "initial rules"),
        "resuming the line writes the Session's System source: {systems:?}"
    );
    let usage = client
        .rpc(
            "session.context.usage",
            json!({"sessionId":sid,"branchId":line}),
        )
        .await;
    assert_ok(&usage);
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":line}),
        )
        .await;
    assert_ok(&compact);
    assert_eq!(compact["result"]["status"], "skipped", "{compact}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    tokio::fs::remove_dir_all(directory).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_changes_match_live_results_after_compaction_and_restart() {
    use super::acp_v2::Peer;
    use super::deletion::{Store, turn};
    use dim_agent_capabilities::host_platform::testing;
    use dim_agent_capabilities::workspace_tools::{self, WorkspaceToolsConfig};
    use std::os::unix::fs::PermissionsExt;

    async fn changes(client: &mut Client, sid: &str) -> Vec<Value> {
        let reply = client
            .rpc(
                "session.history",
                json!({"sessionId":sid,"branchId":"main","after":0,"limit":256}),
            )
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["done"], true);
        reply["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["name"] == "tool-result")
            .map(|event| {
                event["data"]["results"][0]["result"]["structuredContent"]["fileChange"].clone()
            })
            .collect()
    }

    let store = Store::new();
    let socket_dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let config = || ServerConfig {
        unix_path: Some(socket_dir.path().join("server.sock")),
        ..store.config()
    };
    let work = store.0.join("work");
    std::fs::create_dir(&work).unwrap();
    let gate = Arc::new(CompactionGate::default());
    let build = || {
        let mut builder = context_without_tools(Some(initial_configuration()), Some(gate.clone()));
        builder.process_value(Arc::new(testing::platform(&work)));
        workspace_tools::install(
            &mut builder,
            WorkspaceToolsConfig {
                boundary: None,
                output_root: store.0.join("outputs"),
            },
        );
        builder
    };
    let server = serve(build(), config()).await.unwrap();
    let mut client = Client::new_version(&server, true, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":work, "tools":["write","edit"], "permissionPolicy":{"preset":"full-access"},
                "model":{"provider":"mock","modelId":"initial"}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let mut peer = Peer::observe_files(&server, sid, &work).await;
    let mut diffs = Vec::new();
    let mut live = Vec::new();
    for (tool, input, operation) in [
        ("write", json!({"path":"note","content":"a\r\nold"}), "add"),
        (
            "edit",
            json!({"path":"note","edits":[{"oldText":"old","newText":"new"}]}),
            "modify",
        ),
    ] {
        turn(&mut client, sid, &format!("tool:{tool} {input}")).await;
        loop {
            let notice = client.notice("session.event").await;
            let event = &notice["params"]["event"];
            if event["name"] == "tool-result" {
                let result = &event["data"]["results"][0]["result"];
                let change = &result["structuredContent"]["fileChange"];
                assert_eq!(change["operation"], operation, "{result}");
                assert_eq!(change["path"], json!(work.join("note")));
                assert!(
                    change["hunks"]
                        .as_str()
                        .unwrap()
                        .contains("\\ No newline at end of file")
                );
                let diff = peer.live_file_diff().await;
                assert_eq!(
                    diff["changes"],
                    json!([{"path":change["path"],"operation":operation}])
                );
                assert!(
                    diff["patch"]["text"]
                        .as_str()
                        .unwrap()
                        .ends_with(change["hunks"].as_str().unwrap())
                );
                diffs.push(diff);
                live.push(change.clone());
                break;
            }
        }
    }
    std::fs::remove_file(work.join("note")).unwrap();
    assert_eq!(peer.replay_files(sid, &work).await, diffs);
    turn(&mut client, sid, "last turn").await;
    gate.proceed.notify_one();
    let compacted = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_eq!(compacted["result"]["status"], "completed", "{compacted}");
    assert_eq!(changes(&mut client, sid).await, live);
    assert_eq!(peer.replay_files(sid, &work).await, diffs);
    peer.finish().await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = serve(build(), config()).await.unwrap();
    let mut client = Client::new_version(&server, true, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    assert_eq!(changes(&mut client, sid).await, live);
    let mut peer = Peer::observe_files(&server, sid, &work).await;
    assert_eq!(peer.replay_files(sid, &work).await, diffs);
    peer.finish().await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn replay_keeps_a_legacy_display_diff_without_synthesizing_file_changes() {
    let previous = json!({
        "id":"result", "sequence":2, "create_at":1000, "type":"step", "name":"tool-result",
        "data":{
            "turn_id":"turn", "request_id":"request", "call_event_id":"batch",
            "results":[{"call_id":"write", "result":{
                "content":"Wrote note",
                "structuredContent":{
                    "path":"note", "bytesWritten":3, "revision":"a".repeat(64),
                    "diff":"--- /dev/null\n+++ note\n@@ -0,0 +1,1 @@\n+old"
                }
            }}]
        }
    });
    let event = serde_json::from_value(previous.clone()).unwrap();
    assert_eq!(v1_events(&[Arc::new(event)], 0), vec![previous]);
}
