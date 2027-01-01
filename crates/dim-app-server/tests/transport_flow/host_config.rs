use super::{deletion::Store, *};
use dim_agent_capabilities::prompt::state::PromptSnapshot;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_append_survives_profile_changes_and_create_replay() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let params = json!({
        "cwd":store.0, "systemPrompt":"custom\n\nbase", "appendSystemPrompt":"宿主",
        "launchId":uuid::Uuid::new_v4().to_string()
    });
    let created = client.rpc("session.create", params.clone()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let system = || {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .system
    };
    assert_eq!(system(), "custom\n\nbase\n\n宿主");
    let end = session.line("main").unwrap().sequence();
    for at in [0, end] {
        let reply = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&reply);
        let fork = agent
            .get_session(reply["result"]["sessionId"].as_str().unwrap())
            .unwrap();
        let history = chain_events(&fork, "main", ..).await.unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|event| event.kind.key() == "host-config/created")
                .count(),
            1
        );
        assert_eq!(
            fork.line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "custom\n\nbase\n\n宿主"
        );
    }
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"editor","description":"","systemPrompt":"editor","tools":[],
                "model":{"providerId":"mock","modelId":"deterministic"}
            }}),
        )
        .await;
    assert_ok(&profile);
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":id,"branchId":"main","agentId":profile["result"]["agentId"]
                }),
            )
            .await,
    );
    let replay = client.rpc("session.create", params).await;
    assert_ok(&replay);
    assert_eq!(replay["result"]["sessionId"], id);
    assert_eq!(system(), "editor\n\n宿主");
    assert_eq!(session.config().system_prompt, "custom\n\nbase\n\n宿主");
    server.shutdown();
    server.join().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_config_is_adopted_once_per_version_by_each_branch() {
    use dim_agent_capabilities::host_config::{UpdateError, get, update};
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":store.0, "tools":["branch","echo"],"systemPrompt":"original",
                "appendSystemPrompt":"old"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let open = |at| json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"});
    let branch = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let initial = get(&session).unwrap();
    assert_eq!(initial.version, 0);
    let next = update(
        &session,
        initial.clone(),
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec!["wait".into(), "branch".into()]),
            append_system_prompt: Some("new".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(next.version > 0);
    assert!(matches!(
        update(
            &session,
            initial,
            0,
            dim_agent_capabilities::host_config::Patch {
                tools: Some(vec![]),
                ..Default::default()
            },
        )
        .await,
        Err(UpdateError::Conflict { .. })
    ));
    let noop = update(
        &session,
        next.clone(),
        next.version,
        dim_agent_capabilities::host_config::Patch {
            append_system_prompt: Some("new".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(noop.version, next.version);
    let fresh = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&fresh);
    let fresh = fresh["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(fresh).await.unwrap();
    for line in ["main", child, fresh] {
        let state = || session.line(line).unwrap().get::<PromptSnapshot>().unwrap();
        assert_eq!(
            state().system,
            if line == fresh {
                "original\n\nnew"
            } else {
                "original\n\nold"
            }
        );
        for text in ["apply", "keep"] {
            assert_ok(
                &client
                    .rpc(
                        "session.submit",
                        json!({"sessionId":id,"branchId":line,"text":text}),
                    )
                    .await,
            );
            session.idle(line).await.unwrap();
            assert_eq!(state().system, "original\n\nnew");
            let tools = state().configuration.unwrap().tools.unwrap();
            assert_eq!(
                tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                ["wait", "branch"]
            );
        }
        let history = chain_events(&session, line, ..).await.unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|event| event.kind.key() == "host-config/adopted")
                .count(),
            1
        );
    }
    assert_eq!(
        session.config().tools.as_ref().unwrap(),
        &["branch", "echo"]
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[path = "host_config/acp.rs"]
mod acp;
#[path = "host_config/base_prompt.rs"]
mod base_prompt;
#[path = "host_config/instructions.rs"]
mod instructions;
#[path = "host_config/members.rs"]
mod members;
#[path = "host_config/ordering.rs"]
mod ordering;
#[path = "host_config/recovery.rs"]
mod recovery;
#[path = "host_config/skills.rs"]
mod skills;
#[path = "host_config/turns.rs"]
mod turns;
use dim_agent_capabilities::{
    defaults::adapters::EchoModel,
    history::HistoryRenderer,
    host::{ModelChunk, ModelConnection, ModelDriver, ModelStream},
    model_provider::ModelProviderPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_types::{ModelRequest, Usage};
use std::path::{Path, PathBuf};
pub(super) use turns::prepared;

const GET: &str = "session.host_config.get";
const UPDATE: &str = "session.host_config.update";

#[derive(Default)]
pub(super) struct Recorder {
    pub(super) requests: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
    hold: AtomicBool,
    retry: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl ModelDriver for Recorder {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.requests.lock().unwrap().push(request.clone());
        Box::pin(async move {
            if self.hold.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = self.release.notified() => {}
                }
            }
            if self.retry.swap(false, Ordering::SeqCst) {
                use dim_agent_capabilities::host::{HostError, HostErrorKind, ModelFailureFacts};
                return Err(HostError::Failed {
                    message: "transient fixture failure".into(),
                    kind: HostErrorKind::Transport,
                    budget: None,
                    presentation: None,
                    model: Some(Box::new(ModelFailureFacts {
                        kind: dim_agent_types::ModelFailureKind::ServerError,
                        status: Some(503),
                        ..ModelFailureFacts::unknown(None)
                    })),
                });
            }
            let stream = EchoModel.invoke(request, connection, cancel).await?;
            let usage = ModelChunk::Usage(Usage {
                prompt_tokens: 3.0,
                completion_tokens: 1.0,
                total_tokens: 4.0,
                cache_read_tokens: None,
                cache_write_tokens: None,
                reasoning_tokens: None,
                cost: None,
                currency: None,
            });
            Ok(Box::pin(futures_util::stream::iter([Ok(usage)]).chain(stream)) as ModelStream)
        })
    }
}

async fn product(home: &Path, postgres: Option<PathBuf>) -> (RunningServer, Client, Arc<Recorder>) {
    product_with_defaults(home, postgres, dim_agent_runtime::SessionConfig::default()).await
}

async fn product_with_defaults(
    home: &Path,
    postgres: Option<PathBuf>,
    session_defaults: dim_agent_runtime::SessionConfig,
) -> (RunningServer, Client, Arc<Recorder>) {
    let native = home.join("native");
    std::fs::create_dir_all(home.join("user")).unwrap();
    std::fs::create_dir_all(home.join("work")).unwrap();
    let model = Arc::new(Recorder::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        Default::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_codemode::install(&mut builder);
    dim_agent_questions::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.into()),
            platform_home: Some(home.join("user")),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            session_postgres_url_file: postgres,
            session_defaults,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::new_version(&server, false, 3).await;
    (server, client, model)
}

fn assert_request(request: &ModelRequest, id: &str, tools: &[&str], append: &str, absent: &str) {
    assert_eq!(
        request.metadata.as_ref().unwrap().session_id.as_deref(),
        Some(id)
    );
    let names: Vec<_> = request
        .tools
        .as_ref()
        .unwrap()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, tools);
    let system = serde_json::to_string(&request.system).unwrap();
    assert!(system.contains("BASE_HOST") && system.contains("# How to read your input"));
    assert!(system.contains(append), "append={append}");
    assert!(
        !system.contains(absent),
        "append={append} absent={absent}: {system}"
    );
}

async fn create_host(client: &mut Client, home: &Path) -> String {
    create_host_with(client, home, &["glob"]).await
}

async fn create_host_with(client: &mut Client, home: &Path, tools: &[&str]) -> String {
    create_host_with_skills(client, home, tools, None).await
}

async fn create_host_with_skills(
    client: &mut Client,
    home: &Path,
    tools: &[&str],
    skills: Option<Vec<&str>>,
) -> String {
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create",json!({
        "providerId":provider,"displayName":"Fixture",
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"alpha","displayName":"alpha","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32000,2048)}],"enabled":true
    })).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let mut allowed = vec!["read"];
    allowed.extend_from_slice(tools);
    let mut params = json!({
        "cwd":home.join("work"), "tools":tools,"systemPrompt":"BASE_HOST",
        "appendSystemPrompt":"OLD_HOST","permissionPolicy":{"preset":"read-only","allowedTools":allowed}
    });
    if let Some(skills) = skills {
        params["skills"] = json!(skills);
    }
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_host_config_preserves_history_and_replaces_the_model_surface() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    for method in [GET, UPDATE] {
        assert!(client.features.as_array().unwrap().contains(&json!(method)));
    }
    let id = create_host(&mut client, home.path()).await;
    let params = json!({"sessionId":id});
    let initial = client.rpc(GET, params.clone()).await;
    assert_eq!(
        initial["result"],
        json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
    );
    deletion::turn(&mut client, &id, "context-before-update").await;
    std::fs::write(home.path().join("work/note.txt"), "ACTUAL_READ_RESULT").unwrap();
    let tools = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":["read","late"]}),
        )
        .await;
    assert_ok(&tools);
    let version = tools["result"]["version"].as_u64().unwrap();
    assert!(version > 0);
    deletion::turn(&mut client, &id, r#"tool:read {"path":"note.txt"}"#).await;
    let prompt = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"appendSystemPrompt":"NEW_HOST"}),
        )
        .await;
    assert_ok(&prompt);
    assert_eq!(prompt["result"]["tools"], json!(["read", "late"]));
    let version = prompt["result"]["version"].as_u64().unwrap();
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    deletion::turn(&mut client, &id, "second change").await;
    let both = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":[],"appendSystemPrompt":""}),
        )
        .await;
    assert_ok(&both);
    deletion::turn(&mut client, &id, "cleared").await;
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert_request(&requests[0], &id, &["glob"], "OLD_HOST", "NEW_HOST");
        for request in &requests[1..3] {
            assert_request(request, &id, &["read"], "OLD_HOST", "NEW_HOST");
        }
        assert_request(&requests[3], &id, &["read"], "NEW_HOST", "OLD_HOST");
        assert_request(&requests[4], &id, &[], "BASE_HOST", "NEW_HOST");
        let messages = serde_json::to_string(&requests[4].messages).unwrap();
        assert!(
            messages.contains("context-before-update") && messages.contains("ACTUAL_READ_RESULT")
        );
    }
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "model" && e["name"] == "usage")
            .count(),
        5
    );
    assert!(events.iter().any(|e| e["type"] == "context"
        && e["name"] == "configured"
        && e["data"]["tools"][0]["name"] == "read"));
    for private in ["OLD_HOST", "NEW_HOST", "BASE_HOST", "host-config"] {
        assert!(!history.to_string().contains(private));
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_config_rejects_invalid_updates_and_serializes_two_clients() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let mut other = Client::new_version(&server, false, 4).await;
    let mut remote = Client::new_version(&server, true, 3).await;
    let mut legacy = Client::new_version(&server, false, 2).await;
    for method in [GET, UPDATE] {
        let params = if method == GET {
            json!({"sessionId":id})
        } else {
            json!({"sessionId":id,"expectedVersion":0,"tools":[]})
        };
        assert!(other.features.as_array().unwrap().contains(&json!(method)));
        assert!(legacy.features.is_null());
        assert_eq!(
            legacy.rpc(method, params.clone()).await["error"]["code"],
            -32601
        );
        assert_eq!(
            remote.rpc(method, params).await["error"]["data"]["appError"],
            "local_transport_required"
        );
    }
    for mut patch in [
        json!({}),
        json!({"tools":null}),
        json!({"appendSystemPrompt":null}),
        json!({"tools":["read","read"],"appendSystemPrompt":"partial"}),
        json!({"tools":["  "]}),
        json!({"tools":[],"extra":true}),
        json!({"tools":[],"previousAppendSystemPrompt":null}),
        json!({"previousAppendSystemPrompt":"wrong","appendSystemPrompt":"partial","tools":[]}),
    ] {
        patch["sessionId"] = json!(id);
        patch["expectedVersion"] = json!(0);
        let invalid = client.rpc(UPDATE, patch.clone()).await;
        assert_eq!(invalid["error"]["code"], -32602, "{patch} {invalid}");
    }
    let initial = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(
        initial["result"],
        json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
    );
    let policy = client
        .rpc(
            "session.permission.get",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_ok(&policy);
    let request = |name| json!({"sessionId":id,"expectedVersion":0,"tools":[name]});
    let (first, second) = tokio::join!(
        client.rpc(UPDATE, request("read")),
        other.rpc(UPDATE, request("write"))
    );
    let (winner, loser) = if first.get("error").is_some() {
        (second, first)
    } else {
        (first, second)
    };
    assert_ok(&winner);
    assert_eq!(loser["error"]["data"]["appError"], "host_config_conflict");
    let current = winner["result"].clone();
    let noop = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"tools":current["tools"],"expectedVersion":current["version"]}),
        )
        .await;
    assert_eq!(noop["result"], current);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind.key() == "host-config/updated")
            .count(),
        1
    );
    assert_ok(&client.rpc("session.permission.update",json!({"sessionId":id,"branchId":"main",
        "expectedVersion":policy["result"]["version"],"policy":{"preset":"read-only","allowedTools":[],"disallowedTools":["read"]}})).await);
    assert_eq!(
        client.rpc(GET, json!({"sessionId":id})).await["result"],
        current
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn only_source_remains(store: &Store, client: &mut Client, id: &str) {
    for table in [
        "agent_sessions",
        "session_owners",
        "timeline_branches",
        "timeline_events",
        "session_catalog",
    ] {
        let count: i64 = store
            .connection()
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE session_id<>?1"),
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "{table} retained a failed fork");
    }
    let page = client
        .rpc("session.catalog", json!({"includeClosed":true}))
        .await;
    assert_ok(&page);
    let listed = page["result"]["sessions"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{page}");
    assert_eq!(listed[0]["sessionId"], id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_early_fork_rolls_back_when_its_boundary_cannot_be_published() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":store.0,"systemPrompt":"BASE","appendSystemPrompt":"OLD","tools":["echo"]
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let source = agent.get_session(id).unwrap();
    source.idle("main").await.unwrap();
    let before = chain_events(&source, "main", ..).await.unwrap();
    only_source_remains(&store, &mut client, id).await;
    store
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_fork_boundary BEFORE INSERT ON timeline_events
         WHEN NEW.kind='host-config/created' BEGIN SELECT RAISE(ABORT,'reject boundary'); END;",
        )
        .unwrap();
    let params = json!({"sessionId":id,"at":0});
    let failed = client.rpc("session.fork", params.clone()).await;
    assert!(failed.get("error").is_some(), "{failed}");
    only_source_remains(&store, &mut client, id).await;
    assert_eq!(agent.sessions().len(), 1);
    assert_eq!(before, chain_events(&source, "main", ..).await.unwrap());
    store
        .connection()
        .execute_batch("DROP TRIGGER reject_fork_boundary")
        .unwrap();
    drop(client);
    server.shutdown();
    let _ = server.join().await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    only_source_remains(&store, &mut client, id).await;
    let reply = client.rpc("session.fork", params).await;
    assert_ok(&reply);
    let fork = reply["result"]["sessionId"].as_str().unwrap();
    assert_ne!(fork, id);
    for key in [id, fork] {
        let session = agent.get_session(key).unwrap();
        assert_eq!(
            session
                .line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "BASE\n\nOLD"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}
