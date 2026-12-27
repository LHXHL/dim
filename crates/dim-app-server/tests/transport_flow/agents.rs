use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_agents_isolate_sessions_and_listing() {
    for ws in [false, true] {
        let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
        let mut client = Client::new_version(&server, ws, 3).await;

        let first = client.rpc("agent.create", json!({})).await;
        assert_ok(&first);
        let first = first["result"]["agentId"].as_str().unwrap().to_owned();
        let second = client.rpc("agent.create", json!({})).await;
        assert_ok(&second);
        let second = second["result"]["agentId"].as_str().unwrap().to_owned();
        assert_ne!(first, second);

        let mut params = create(json!([]));
        params["agentId"] = json!(first);
        let created = client.rpc("session.create", params).await;
        assert_ok(&created);
        let first_session = created["result"]["sessionId"].as_str().unwrap().to_owned();
        let mut params = create(json!([]));
        params["agentId"] = json!(second);
        let created = client.rpc("session.create", params).await;
        assert_ok(&created);
        let second_session = created["result"]["sessionId"].as_str().unwrap().to_owned();

        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":first_session,"branchId":"main","text":"one"}),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":second_session,"branchId":"main","text":"two"}),
                )
                .await,
        );

        let listed = client.rpc("agent.list", json!({})).await;
        let agents = listed["result"].as_array().unwrap();
        assert_eq!(agents.len(), 3);
        let first_info = agents
            .iter()
            .find(|info| info["agentId"] == first.as_str())
            .unwrap();
        assert_eq!(first_info["default"], false);
        assert_eq!(first_info["sessions"], 1);
        let default_info = agents.iter().find(|info| info["default"] == true).unwrap();
        assert_eq!(default_info["sessions"], 0);
        assert_ne!(default_info["agentId"], first.as_str());

        let listed = client.rpc("session.summaries", json!({})).await;
        let sessions = listed["result"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        for session in sessions {
            let owner = session["agentId"].as_str().unwrap();
            assert!(owner == first || owner == second);
        }
        let listed = client
            .rpc("session.summaries", json!({"agentId":first}))
            .await;
        let sessions = listed["result"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["agentId"], first.as_str());
        assert_eq!(sessions[0]["sessionId"], first_session.as_str());

        let ping = client.rpc("daemon.ping", json!({})).await;
        assert_eq!(ping["result"]["sessions"], 2);

        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_close_settles_sessions_and_leaves_other_agents() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let first = client.rpc("agent.create", json!({})).await;
    let first = first["result"]["agentId"].as_str().unwrap().to_owned();
    let second = client.rpc("agent.create", json!({})).await;
    let second = second["result"]["agentId"].as_str().unwrap().to_owned();

    let mut params = create(json!([]));
    params["agentId"] = json!(first);
    let closed_session = client.rpc("session.create", params).await;
    let closed_session = closed_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut params = create(json!([]));
    params["agentId"] = json!(second);
    let kept_session = client.rpc("session.create", params).await;
    let kept_session = kept_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":closed_session}))
            .await,
    );

    assert_ok(&client.rpc("agent.close", json!({"agentId":first})).await);
    let closed = client.notice("session.closed").await;
    assert_eq!(closed["params"]["sessionId"], closed_session.as_str());

    let error = client
        .rpc(
            "session.submit",
            json!({"sessionId":closed_session,"branchId":"main","text":"late"}),
        )
        .await;
    assert_eq!(error["error"]["data"]["appError"], "session_closed");

    let listed = client.rpc("agent.list", json!({})).await;
    let agents = listed["result"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    assert!(agents.iter().all(|info| info["agentId"] != first.as_str()));

    let repeated = client.rpc("agent.close", json!({"agentId":first})).await;
    assert_eq!(repeated["error"]["data"]["appError"], "agent_unknown");
    let unknown = client
        .rpc("agent.close", json!({"agentId":"missing"}))
        .await;
    assert_eq!(unknown["error"]["data"]["appError"], "agent_unknown");

    let default_agent = client.rpc("agent.list", json!({})).await["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["default"] == true)
        .unwrap()["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = client
        .rpc("agent.close", json!({"agentId":default_agent}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "agent_default");

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":kept_session,"branchId":"main","text":"still here"}),
            )
            .await,
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_versions_stay_on_the_default_agent() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;

    let mut first = Client::new_version(&server, false, 1).await;
    let created = first.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let legacy_session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &first
            .rpc(
                "session.submit",
                json!({"sessionId":legacy_session,"text":"v1"}),
            )
            .await,
    );
    let listed = first.rpc("session.summaries", json!({})).await;
    assert_eq!(
        listed["error"]["data"]["appError"], "unknown_method",
        "v1 has no Session listing: {listed}"
    );
    let rejected = first.rpc("agent.create", json!({})).await;
    assert_eq!(rejected["error"]["data"]["appError"], "unknown_method");
    let mut with_agent = create(json!([]));
    with_agent["agentId"] = json!("anything");
    let rejected = first.rpc("session.create", with_agent).await;
    assert_eq!(rejected["error"]["code"], -32602);

    let mut second = Client::new_version(&server, false, 2).await;
    let created = second.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);

    let mut third = Client::new_version(&server, false, 3).await;
    let created = third.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let listed = third.rpc("agent.list", json!({})).await;
    let default_info = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["default"] == true)
        .unwrap();
    assert_eq!(default_info["sessions"], 3);
    let mut params = create(json!([]));
    params["agentId"] = json!("missing");
    let unknown = third.rpc("session.create", params).await;
    assert_eq!(unknown["error"]["data"]["appError"], "agent_unknown");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_reload_keeps_every_agent() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let extra = client.rpc("agent.create", json!({})).await;
    let extra = extra["result"]["agentId"].as_str().unwrap().to_owned();
    let mut params = create(json!([]));
    params["agentId"] = json!(extra);
    assert_ok(&client.rpc("session.create", params).await);

    server.restart("Agents").await.unwrap();

    let listed = client.rpc("agent.list", json!({})).await;
    let agents = listed["result"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    let kept = agents
        .iter()
        .find(|agent| agent["agentId"] == extra)
        .unwrap();
    assert_eq!(kept["sessions"], 1);
    let fresh = Client::new_version(&server, false, 3).await;
    assert_eq!(fresh.instance, client.instance);

    server.shutdown();
    server.join().await.unwrap();
}

async fn launch_with_plugin<P>(new: impl Fn() -> P + Send + Sync + 'static) -> RunningServer
where
    P: Plugin,
{
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    let name = new().name().to_owned();
    builder.require_feature(Feature::new(name.clone()).session(name, move |_| Ok(Box::new(new()))));
    let socket_dir = private_temp_dir("dim-agent-agents-test-");
    let config = ServerConfig {
        unix_path: Some(socket_dir.path().join("server.sock")),
        ..ServerConfig::default()
    };
    let server = serve(builder, config).await.unwrap();
    hold_temp_dir(socket_dir);
    server
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_close_waits_for_a_concurrent_agent_close_settlement() {
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = launch_with_plugin({
        let gate = gate.clone();
        let fail = fail.clone();
        move || GatedCleanup {
            gate: gate.clone(),
            fail: fail.clone(),
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;

    let agent = client.rpc("agent.create", json!({})).await;
    assert_ok(&agent);
    let agent = agent["result"]["agentId"].as_str().unwrap().to_owned();
    let mut params = create(json!([]));
    params["agentId"] = json!(agent);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let closing = client.send("agent.close", json!({"agentId":agent})).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let listed = client.rpc("agent.list", json!({})).await;
        let gone = listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|info| info["agentId"] != agent.as_str());
        if gone {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "agent.close did not remove the Agent from the live index"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let session_close = client.send("session.close", json!({"sessionId":sid})).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), client.response(session_close))
            .await
            .is_err(),
        "session.close must wait for the Agent's settlement"
    );

    gate.notify_one();
    let session_reply = client.response(session_close).await;
    assert_ok(&session_reply);
    assert_ok(&client.response(closing).await);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_close_cleanup_failure_returns_a_fixed_outbound_message() {
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = launch_with_plugin({
        let fail = fail.clone();
        move || super::reload::FailingCleanup(fail.clone())
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;

    let agent = client.rpc("agent.create", json!({})).await;
    assert_ok(&agent);
    let agent = agent["result"]["agentId"].as_str().unwrap().to_owned();
    let mut params = create(json!([]));
    params["agentId"] = json!(agent);
    assert_ok(&client.rpc("session.create", params).await);

    let failed = client.rpc("agent.close", json!({"agentId":agent})).await;
    assert_eq!(failed["error"]["code"], -32000);
    assert_eq!(failed["error"]["message"], "Agent unload failed");
    assert!(failed["error"].get("data").is_none());

    let listed = client.rpc("agent.list", json!({})).await;
    let agents = listed["result"].as_array().unwrap();
    assert!(agents.iter().all(|info| info["agentId"] != agent.as_str()));

    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let next = client.rpc("agent.create", json!({})).await;
    assert_ok(&next);
    let next = next["result"]["agentId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("agent.close", json!({"agentId":next})).await);

    server.shutdown();
    server.join().await.unwrap();
}

struct GatedCleanup {
    gate: std::sync::Arc<tokio::sync::Notify>,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Plugin for GatedCleanup {
    type Deps = ();
    fn name(&self) -> &'static str {
        "test.gated-cleanup"
    }
    async fn apply(&self, ctx: &rutis::Ctx, (): Self::Deps) -> rutis::Result {
        let gate = self.gate.clone();
        let fail = self.fail.clone();
        ctx.effect(move || async move {
            gate.notified().await;
            if fail.load(std::sync::atomic::Ordering::SeqCst) {
                Err(rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                    "cleanup".into(),
                )))
            } else {
                Ok(())
            }
        })?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_close_reports_the_settlement_failure_of_a_concurrent_agent_close() {
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = launch_with_plugin({
        let gate = gate.clone();
        let fail = fail.clone();
        move || GatedCleanup {
            gate: gate.clone(),
            fail: fail.clone(),
        }
    })
    .await;
    let mut client = Client::new_version(&server, false, 3).await;

    let agent = client.rpc("agent.create", json!({})).await;
    assert_ok(&agent);
    let agent = agent["result"]["agentId"].as_str().unwrap().to_owned();
    let mut params = create(json!([]));
    params["agentId"] = json!(agent);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let closing = client.send("agent.close", json!({"agentId":agent})).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let listed = client.rpc("agent.list", json!({})).await;
        let gone = listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|info| info["agentId"] != agent.as_str());
        if gone {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "agent.close did not remove the Agent from the live index"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let session_close = client.send("session.close", json!({"sessionId":sid})).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(300), client.response(session_close))
            .await
            .is_err(),
        "session.close must wait for the Agent's settlement"
    );

    gate.notify_one();
    let session_reply = client.response(session_close).await;
    assert_eq!(session_reply["error"]["code"], -32000);
    assert_eq!(session_reply["error"]["message"], "Session cleanup failed");
    let agent_reply = client.response(closing).await;
    assert_eq!(agent_reply["error"]["message"], "Agent unload failed");

    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Default)]
struct RecordingModel(std::sync::Mutex<Vec<Arc<dim_agent_types::ModelRequest>>>);
impl dim_agent_capabilities::host::ModelDriver for RecordingModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: dim_agent_capabilities::host::ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, dim_agent_capabilities::host::ModelStream> {
        self.0.lock().unwrap().push(request.clone());
        dim_agent_capabilities::defaults::adapters::EchoModel.invoke(
            request,
            dim_agent_capabilities::host::ModelConnection::Local,
            cancel,
        )
    }
}
impl RecordingModel {
    fn last(&self) -> (Value, Vec<String>, String) {
        let request = serde_json::to_value(&**self.0.lock().unwrap().last().unwrap()).unwrap();
        let mut tools: Vec<String> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        tools.sort();
        let model = request["modelId"].as_str().unwrap().to_owned();
        (request["system"].clone(), tools, model)
    }
}

fn assert_composed_guide(system: &str) {
    assert_eq!(
        system.matches("# How to read your input").count(),
        1,
        "{system:?}"
    );
    assert!(
        system.ends_with("they do not renew any permission."),
        "{system:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_profile_supplies_session_defaults() {
    use dim_agent_capabilities::{
        defaults::adapters::DefaultPrepareModelPlugin,
        history::HistoryRenderer,
        host::{
            CompactionStrategyHost, ContextModelHost, IdentityContext, ModelHost,
            PrepareContextHost,
        },
    };
    let model = Arc::new(RecordingModel::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model.clone())))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    let socket_dir = private_temp_dir("dim-agent-profile-test-");
    let config = ServerConfig {
        unix_path: Some(socket_dir.path().join("server.sock")),
        ..ServerConfig::default()
    };
    let server = serve(builder, config).await.unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    async fn turn(client: &mut Client, params: Value) -> Value {
        let created = client.rpc("session.create", params).await;
        assert_ok(&created);
        let session = created["result"]["sessionId"].clone();
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":session,"branchId":"main","text":"hi"}),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":session,"branchId":"main"}),
                )
                .await,
        );
        created
    }

    let agent = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"reviewer",
                "description":"Reviews changes",
                "systemPrompt":"You review.",
                "tools":["echo"],
                "model":{"providerId":"mock","modelId":"profiled"}
            }}),
        )
        .await;
    assert_ok(&agent);
    let agent = agent["result"]["agentId"].clone();

    let listed = client.rpc("agent.list", json!({})).await;
    let agents = listed["result"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    let info = agents.iter().find(|info| info["agentId"] == agent).unwrap();
    assert_eq!(info["name"], "reviewer");
    assert_eq!(info["description"], "Reviews changes");
    assert_eq!(info["sessions"], 0);
    let default = agents.iter().find(|info| info["default"] == true).unwrap();
    assert_eq!(default["name"], "default");
    assert_eq!(default["description"], "");

    let cwd = std::env::temp_dir();
    let created = turn(&mut client, json!({"cwd":cwd,"agentId":agent})).await;
    assert_eq!(created["result"]["model"]["modelId"], "profiled");
    let (system, tools, model_id) = model.last();
    assert_eq!(tools, vec!["echo".to_string()]);
    assert_eq!(model_id, "profiled");
    let system = system.as_str().expect("the request's system text");
    assert!(
        system.starts_with("You review.\n\n# How to read your input"),
        "{system:?}"
    );
    assert_composed_guide(system);

    let created = turn(
        &mut client,
        json!({"cwd":cwd,"agentId":agent,"systemPrompt":"Explicit.","tools":["wait"],"model":{"modelId":"explicit"}}),
    )
    .await;
    assert_eq!(created["result"]["model"]["providerId"], "mock");
    assert_eq!(created["result"]["model"]["modelId"], "explicit");
    let (system, tools, model_id) = model.last();
    assert_eq!(tools, vec!["wait".to_string()]);
    assert_eq!(model_id, "explicit");
    let system = system.as_str().expect("the request's system text");
    assert!(
        system.starts_with("Explicit.\n\n# How to read your input"),
        "{system:?}"
    );
    assert_composed_guide(system);

    let defaults = ServerConfig::default().session_defaults;
    let mut tools = defaults.tools.clone().unwrap();
    tools.sort();
    turn(&mut client, json!({"cwd":cwd})).await;
    let (system, declared, model_id) = model.last();
    assert_eq!(declared, tools);
    assert_eq!(model_id, defaults.model.model_id);
    let system = system.as_str().expect("the request's system text");
    assert!(system.starts_with("# How to read your input"), "{system:?}");
    assert_composed_guide(system);
    let plain = client.rpc("agent.create", json!({})).await;
    assert_ok(&plain);
    turn(
        &mut client,
        json!({"cwd":cwd,"agentId":plain["result"]["agentId"]}),
    )
    .await;
    let (system, declared, model_id) = model.last();
    assert_eq!(declared, tools);
    assert_eq!(model_id, defaults.model.model_id);
    let system = system.as_str().expect("the request's system text");
    assert!(system.starts_with("# How to read your input"), "{system:?}");
    assert_composed_guide(system);

    let pending = client
        .rpc(
            "agent.create",
            json!({"profile":{"name":"pending","description":"","systemPrompt":"","tools":["branch","missing"]}}),
        )
        .await;
    assert_ok(&pending);
    let bare = client
        .rpc(
            "agent.create",
            json!({"profile":{"name":"bare","description":""}}),
        )
        .await;
    assert_ok(&bare);
    turn(
        &mut client,
        json!({"cwd":cwd,"agentId":bare["result"]["agentId"]}),
    )
    .await;
    let (system, declared, _) = model.last();
    assert!(
        declared.len() > tools.len() && tools.iter().all(|tool| declared.contains(tool)),
        "a profile without tools declares the full set, not the default mount list: {declared:?}"
    );
    let system = system.as_str().expect("the request's system text");
    assert!(
        system.starts_with("# How to read your input"),
        "a profile without systemPrompt adds no role prompt: {system:?}"
    );
    let duplicated = client
        .rpc(
            "agent.create",
            json!({"profile":{"name":"twice","description":"","systemPrompt":"","tools":["echo","echo"]}}),
        )
        .await;
    assert_eq!(
        duplicated["error"]["data"]["appError"],
        "agent_build_failed"
    );
    let listed = client.rpc("agent.list", json!({})).await;
    assert_eq!(listed["result"].as_array().unwrap().len(), 5);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn product_session_model_priority_is_request_then_profile_then_default() {
    let home = std::env::temp_dir().join(format!("dim-profile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let capabilities = dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384);
    let models = ["alpha", "beta"].map(
        |id| json!({"modelId":id,"displayName":id,"status":"active","capabilities":capabilities}),
    );
    assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000002","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"http://localhost/v1","auth":{"type":"anonymous"}},"models":models,"enabled":true})).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000002","modelId":"alpha"}),
            )
            .await,
    );
    let profiled = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"profiled","description":"fixture","systemPrompt":"work","tools":[],
                "model":{"providerId":"018ec73f-0000-7000-8000-000000000002","modelId":"beta"}
            }}),
        )
        .await;
    assert_ok(&profiled);
    for (agent, explicit, expected) in [
        (
            Some(profiled["result"]["agentId"].clone()),
            Some("alpha"),
            "alpha",
        ),
        (None, None, "alpha"),
        (Some(profiled["result"]["agentId"].clone()), None, "beta"),
    ] {
        let mut params = json!({"cwd":home});
        if let Some(agent) = agent {
            params["agentId"] = agent;
        }
        if let Some(model) = explicit {
            params["model"] =
                json!({"provider":"018ec73f-0000-7000-8000-000000000002","modelId":model});
        }
        let created = client.rpc("session.create", params).await;
        assert_ok(&created);
        assert_eq!(created["result"]["model"]["modelId"], expected);
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_agent_crud_persists_protects_and_preserves_existing_sessions() {
    use super::deletion::Store;
    use dim_agent_capabilities::{
        defaults::adapters::DefaultPrepareModelPlugin,
        history::HistoryRenderer,
        host::{
            CompactionStrategyHost, ContextModelHost, IdentityContext, ModelHost,
            PrepareContextHost,
        },
    };

    fn stored_skills(store: &Store, session: &str) -> Option<Vec<String>> {
        let connection = store.connection();
        let config: String = connection
            .query_row(
                "SELECT config FROM agent_sessions WHERE session_id=?1",
                [session],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<dim_agent_runtime::SessionConfig>(&config)
            .unwrap()
            .skills
    }

    let store = Store::new();
    let launch_recording = |model: Arc<RecordingModel>, mut config: ServerConfig| async move {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::install(&mut builder);
        builder
            .session_value(Arc::new(HistoryRenderer::default()))
            .process_value(Arc::new(ModelHost(model)))
            .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
            .session_value(Arc::new(ContextModelHost(None)))
            .session_value(Arc::new(CompactionStrategyHost(None)))
            .require_feature(
                Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                    Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
                }),
            );
        dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
        let socket_dir = private_temp_dir("dim-agent-crud-test-");
        config.unix_path = Some(socket_dir.path().join("server.sock"));
        let server = serve(builder, config).await.unwrap();
        hold_temp_dir(socket_dir);
        server
    };

    let model = Arc::new(RecordingModel::default());
    let server = launch_recording(model.clone(), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let features = client.features.as_array().unwrap();
    for expected in ["agent.get", "agent.update", "agent.delete"] {
        assert!(
            features.contains(&json!(expected)),
            "hello features missing {expected}: {features:?}"
        );
    }

    let mut legacy = Client::new_version(&server, false, 2).await;
    for (method, params) in [
        ("agent.get", json!({"agentId": "any"})),
        (
            "agent.update",
            json!({
                "agentId": "any",
                "profile": {
                    "name": "v2",
                    "description": "",
                    "systemPrompt": "",
                    "tools": []
                }
            }),
        ),
        ("agent.delete", json!({"agentId": "any"})),
    ] {
        let rejected = legacy.rpc(method, params).await;
        assert_eq!(
            rejected["error"]["data"]["appError"], "unknown_method",
            "protocol v2 must reject {method}: {rejected}"
        );
    }
    drop(legacy);

    let default_id = client.rpc("agent.list", json!({})).await["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["default"] == true)
        .unwrap()["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let default_detail = client
        .rpc("agent.get", json!({"agentId": default_id}))
        .await;
    assert_ok(&default_detail);
    assert_eq!(default_detail["result"]["default"], true);
    assert_eq!(default_detail["result"]["profile"]["name"], "default");

    let initial_profile = json!({
        "name": "Reviewer",
        "description": "Checks diffs",
        "systemPrompt": "Initial review prompt.",
        "tools": ["echo"],
        "skills": ["docs-style"],
        "model": {"providerId": "mock", "modelId": "v1"}
    });
    let created = client
        .rpc("agent.create", json!({"profile": initial_profile}))
        .await;
    assert_ok(&created);
    let agent_id = created["result"]["agentId"].as_str().unwrap().to_owned();

    let fetched = client.rpc("agent.get", json!({"agentId": agent_id})).await;
    assert_ok(&fetched);
    assert_eq!(fetched["result"]["agentId"], agent_id);
    assert_eq!(fetched["result"]["default"], false);
    assert_eq!(fetched["result"]["name"], "Reviewer");
    assert_eq!(fetched["result"]["description"], "Checks diffs");
    assert_eq!(fetched["result"]["sessions"], 0);
    assert_eq!(fetched["result"]["profile"], initial_profile);

    let update_default = client
        .rpc(
            "agent.update",
            json!({"agentId": default_id, "profile": initial_profile}),
        )
        .await;
    assert_eq!(update_default["error"]["data"]["appError"], "agent_default");
    let delete_default = client
        .rpc("agent.delete", json!({"agentId": default_id}))
        .await;
    assert_eq!(delete_default["error"]["data"]["appError"], "agent_default");

    let unknown_get = client.rpc("agent.get", json!({"agentId": "missing"})).await;
    assert_eq!(unknown_get["error"]["data"]["appError"], "agent_unknown");
    let unknown_update = client
        .rpc(
            "agent.update",
            json!({"agentId": "missing", "profile": initial_profile}),
        )
        .await;
    assert_eq!(unknown_update["error"]["data"]["appError"], "agent_unknown");
    let unknown_delete = client
        .rpc("agent.delete", json!({"agentId": "missing"}))
        .await;
    assert_eq!(unknown_delete["error"]["data"]["appError"], "agent_unknown");

    let duplicate_tools = client
        .rpc(
            "agent.update",
            json!({
                "agentId": agent_id,
                "profile": {
                    "name": "Bad",
                    "description": "",
                    "systemPrompt": "",
                    "tools": ["echo", "echo"]
                }
            }),
        )
        .await;
    assert_eq!(duplicate_tools["error"]["code"], -32602);

    let duplicate_skills = client
        .rpc(
            "agent.update",
            json!({
                "agentId": agent_id,
                "profile": {
                    "name": "Bad",
                    "description": "",
                    "systemPrompt": "",
                    "skills": ["docs-style", "docs-style"]
                }
            }),
        )
        .await;
    assert_eq!(duplicate_skills["error"]["code"], -32602);

    let cwd = std::env::temp_dir();
    let existing_session = client
        .rpc("session.create", json!({"cwd": cwd, "agentId": agent_id}))
        .await;
    assert_ok(&existing_session);
    let existing_sid = existing_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": existing_sid, "branchId": "main", "text": "before update"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": existing_sid, "branchId": "main"}),
            )
            .await,
    );
    let (system_before, tools_before, model_before) = model.last();
    assert!(
        system_before
            .as_str()
            .unwrap()
            .starts_with("Initial review prompt."),
        "{system_before:?}"
    );
    assert_eq!(tools_before, vec!["echo".to_string()]);
    assert_eq!(model_before, "v1");
    assert_eq!(
        stored_skills(&store, &existing_sid),
        Some(vec!["docs-style".to_string()])
    );

    let updated_profile = json!({
        "name": "Auditor",
        "description": "Deep audit",
        "systemPrompt": "Updated audit prompt.",
        "tools": ["wait"],
        "skills": ["release-ops"],
        "model": {"providerId": "mock", "modelId": "v2"}
    });
    let updated = client
        .rpc(
            "agent.update",
            json!({"agentId": agent_id, "profile": updated_profile}),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(updated["result"]["agentId"], agent_id);
    assert_eq!(updated["result"]["name"], "Auditor");
    assert_eq!(updated["result"]["description"], "Deep audit");
    assert_eq!(updated["result"]["sessions"], 1);
    assert_eq!(updated["result"]["profile"], updated_profile);

    let listed = client.rpc("agent.list", json!({})).await;
    let listed_entry = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["agentId"] == agent_id)
        .unwrap();
    assert_eq!(listed_entry["name"], "Auditor");
    assert_eq!(listed_entry["description"], "Deep audit");

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": existing_sid, "branchId": "main", "text": "still old"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": existing_sid, "branchId": "main"}),
            )
            .await,
    );
    let (system_existing, tools_existing, model_existing) = model.last();
    assert!(
        system_existing
            .as_str()
            .unwrap()
            .starts_with("Initial review prompt."),
        "existing Session must keep its adopted prompt: {system_existing:?}"
    );
    assert_eq!(tools_existing, vec!["echo".to_string()]);
    assert_eq!(model_existing, "v1");
    assert_eq!(
        stored_skills(&store, &existing_sid),
        Some(vec!["docs-style".to_string()])
    );

    let new_session = client
        .rpc("session.create", json!({"cwd": cwd, "agentId": agent_id}))
        .await;
    assert_ok(&new_session);
    let new_sid = new_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(new_session["result"]["model"]["modelId"], "v2");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": new_sid, "branchId": "main", "text": "uses updated"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": new_sid, "branchId": "main"}),
            )
            .await,
    );
    let (system_new, tools_new, model_new) = model.last();
    assert!(
        system_new
            .as_str()
            .unwrap()
            .starts_with("Updated audit prompt."),
        "new Session must observe updated profile: {system_new:?}"
    );
    assert_eq!(tools_new, vec!["wait".to_string()]);
    assert_eq!(model_new, "v2");
    assert_eq!(
        stored_skills(&store, &new_sid),
        Some(vec!["release-ops".to_string()])
    );

    let default_session = client.rpc("session.create", json!({"cwd": cwd})).await;
    assert_ok(&default_session);
    let default_sid = default_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let adopted = client
        .rpc(
            "session.agent.update",
            json!({"sessionId": default_sid, "branchId": "main", "agentId": agent_id}),
        )
        .await;
    assert_ok(&adopted);
    assert_eq!(adopted["result"]["outcome"], "adopted");
    assert_eq!(stored_skills(&store, &default_sid), None);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": default_sid, "branchId": "main", "text": "adopted updated"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": default_sid, "branchId": "main"}),
            )
            .await,
    );
    let (system_adopted, _, model_adopted) = model.last();
    assert!(
        system_adopted
            .as_str()
            .unwrap()
            .starts_with("Updated audit prompt."),
        "session.agent.update must adopt updated prompt: {system_adopted:?}"
    );
    assert_eq!(model_adopted, "v2");

    let in_use_live = client
        .rpc("agent.delete", json!({"agentId": agent_id}))
        .await;
    assert_eq!(in_use_live["error"]["data"]["appError"], "agent_in_use");

    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": new_sid}))
            .await,
    );
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": default_sid}))
            .await,
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let model_restarted = Arc::new(RecordingModel::default());
    let server = launch_recording(model_restarted, store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let after_restart = client.rpc("agent.get", json!({"agentId": agent_id})).await;
    assert_ok(&after_restart);
    assert_eq!(after_restart["result"]["name"], "Auditor");
    assert_eq!(after_restart["result"]["profile"], updated_profile);
    assert_eq!(after_restart["result"]["sessions"], 0);

    let in_use_stored = client
        .rpc("agent.delete", json!({"agentId": agent_id}))
        .await;
    assert_eq!(
        in_use_stored["error"]["data"]["appError"], "agent_in_use",
        "unloaded stored session_owners reference must block deletion: {in_use_stored}"
    );
    assert_ok(&client.rpc("agent.get", json!({"agentId": agent_id})).await);

    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": existing_sid}))
            .await,
    );
    assert_ok(
        &client
            .rpc("agent.delete", json!({"agentId": agent_id}))
            .await,
    );
    let gone = client.rpc("agent.get", json!({"agentId": agent_id})).await;
    assert_eq!(gone["error"]["data"]["appError"], "agent_unknown");
    let listed = client.rpc("agent.list", json!({})).await;
    assert!(
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|info| info["agentId"] != agent_id)
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_recording(Arc::new(RecordingModel::default()), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let still_gone = client.rpc("agent.get", json!({"agentId": agent_id})).await;
    assert_eq!(
        still_gone["error"]["data"]["appError"], "agent_unknown",
        "deleted custom Agent must not reappear after restart"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_custom_agent_remains_gettable_updatable_and_deletable_across_restart() {
    use super::deletion::Store;

    let store = Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let deleted_id = client
        .rpc(
            "agent.create",
            json!({
                "profile": {
                    "name": "ClosedDelete",
                    "description": "Created then closed then deleted",
                    "systemPrompt": "Initial prompt."
                }
            }),
        )
        .await["result"]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated_id = client
        .rpc(
            "agent.create",
            json!({
                "profile": {
                    "name": "ClosedUpdate",
                    "description": "Created then closed then updated",
                    "systemPrompt": "Before update."
                }
            }),
        )
        .await["result"]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let busy_id = client
        .rpc(
            "agent.create",
            json!({
                "profile": {
                    "name": "ClosedBusy",
                    "description": "Owns a session when closed",
                    "systemPrompt": "Busy prompt."
                }
            }),
        )
        .await["result"]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();

    let busy_sid = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir().to_str().unwrap(), "agentId": busy_id}),
        )
        .await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!busy_sid.is_empty());

    for id in [&deleted_id, &updated_id, &busy_id] {
        assert_ok(&client.rpc("agent.close", json!({"agentId": id})).await);
    }

    let got_closed = client
        .rpc("agent.get", json!({"agentId": deleted_id}))
        .await;
    assert_ok(&got_closed);
    assert_eq!(got_closed["result"]["name"], "ClosedDelete");
    assert_eq!(got_closed["result"]["sessions"], 0);

    let new_profile = json!({
        "name": "ClosedUpdated",
        "description": "Updated while closed",
        "systemPrompt": "After closed update."
    });
    let updated = client
        .rpc(
            "agent.update",
            json!({"agentId": updated_id, "profile": new_profile}),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(updated["result"]["name"], "ClosedUpdated");
    assert_eq!(updated["result"]["profile"], new_profile);

    assert_ok(
        &client
            .rpc("agent.delete", json!({"agentId": deleted_id}))
            .await,
    );
    let gone = client
        .rpc("agent.get", json!({"agentId": deleted_id}))
        .await;
    assert_eq!(gone["error"]["data"]["appError"], "agent_unknown");

    let still_busy = client
        .rpc("agent.delete", json!({"agentId": busy_id}))
        .await;
    assert_eq!(
        still_busy["error"]["data"]["appError"], "agent_in_use",
        "closing an Agent with persisted Sessions must still refuse deletion: {still_busy}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let deleted_after_restart = client
        .rpc("agent.get", json!({"agentId": deleted_id}))
        .await;
    assert_eq!(
        deleted_after_restart["error"]["data"]["appError"], "agent_unknown",
        "deleted closed custom Agent must not reappear after restart"
    );
    let updated_after_restart = client
        .rpc("agent.get", json!({"agentId": updated_id}))
        .await;
    assert_ok(&updated_after_restart);
    assert_eq!(updated_after_restart["result"]["name"], "ClosedUpdated");
    assert_eq!(updated_after_restart["result"]["profile"], new_profile);

    let busy_after_restart = client.rpc("agent.get", json!({"agentId": busy_id})).await;
    assert_ok(&busy_after_restart);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_only_server_allows_agent_list_but_refuses_agent_get_update_and_delete() {
    use super::deletion::Store;

    let store = Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut writer = Client::new_version(&server, false, 4).await;
    let custom_id = writer
        .rpc(
            "agent.create",
            json!({
                "profile": {
                    "name": "PrivatePrompt",
                    "description": "Contains private system prompt",
                    "systemPrompt": "Top secret instructions."
                }
            }),
        )
        .await["result"]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &writer
            .rpc("agent.close", json!({"agentId": custom_id}))
            .await,
    );
    drop(writer);
    server.shutdown();
    server.join().await.unwrap();

    let mut ro_config = store.config();
    ro_config.session_execution = false;
    let ro_server = try_launch_with(Arc::new(MockTools), ro_config, |_| {})
        .await
        .unwrap();
    let mut reader = Client::new_version(&ro_server, false, 4).await;
    let features = reader.features.as_array().unwrap();
    for forbidden in ["agent.get", "agent.update", "agent.delete"] {
        assert!(
            !features.contains(&json!(forbidden)),
            "directory-only server must not advertise {forbidden}: {features:?}"
        );
    }

    let listed = reader.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let agents = listed["result"].as_array().unwrap();
    assert!(
        agents
            .iter()
            .all(|entry| entry.get("profile").is_none() && entry.get("systemPrompt").is_none()),
        "agent.list must expose metadata only: {listed}"
    );

    let got = reader.rpc("agent.get", json!({"agentId": custom_id})).await;
    assert_eq!(
        got["error"]["data"]["appError"], "product_integration_pending",
        "directory-only server must refuse agent.get for full profile access: {got}"
    );
    let updated = reader
        .rpc(
            "agent.update",
            json!({
                "agentId": custom_id,
                "profile": {
                    "name": "Blocked",
                    "description": "Blocked",
                    "systemPrompt": "Blocked."
                }
            }),
        )
        .await;
    assert_eq!(
        updated["error"]["data"]["appError"],
        "product_integration_pending"
    );
    let deleted = reader
        .rpc("agent.delete", json!({"agentId": custom_id}))
        .await;
    assert_eq!(
        deleted["error"]["data"]["appError"],
        "product_integration_pending"
    );

    drop(reader);
    ro_server.shutdown();
    ro_server.join().await.unwrap();
}
