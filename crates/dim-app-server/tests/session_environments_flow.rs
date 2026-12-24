use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    environment::{MountTarget, SERVICE_FS_HOST, SERVICE_HOST_PLATFORM},
    history::HistoryRenderer,
    host::{HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream},
    model_provider::ModelProviderPlugin,
    shell_session::{CallContext, ShellCommandRequest, ShellSession},
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{AgentBuilder, AgentConfig, Session};
use dim_agent_types::{EventKind, ModelRequest, ToolCall, ToolContent, ToolMode, TurnOutcome};
use dim_app_server::endpoint::{EndpointConfig, serve_channel};
use dim_app_server::environment::ExecutionEnvironments;
use dim_app_server::{RunningServer, ServerConfig, serve};
use rutis::host::{FiberState, FiberView};
use rutis_bridge::memory;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
use tokio_util::sync::CancellationToken;

const WAIT_TIMEOUT: Duration = Duration::from_secs(15);

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = PathBuf::from("/tmp").join(format!("dim-senv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("local")).unwrap();
        std::fs::create_dir_all(dir.join("worker-a")).unwrap();
        std::fs::create_dir_all(dir.join("worker-b")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn local_dir(&self) -> PathBuf {
        self.0.join("local")
    }

    fn worker_a(&self) -> PathBuf {
        self.0.join("worker-a")
    }

    fn worker_b(&self) -> PathBuf {
        self.0.join("worker-b")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type CapturedRequests = Arc<Mutex<Vec<Arc<ModelRequest>>>>;
type ScriptBatch<'a> = Vec<(&'a str, Value)>;

struct CapturingScriptedModel {
    rounds: Mutex<std::collections::VecDeque<Vec<(String, Value)>>>,
    requests: CapturedRequests,
}

impl CapturingScriptedModel {
    fn new(rounds: Vec<ScriptBatch<'_>>) -> (Arc<Self>, CapturedRequests) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let queue = rounds
            .into_iter()
            .map(|batch| {
                batch
                    .into_iter()
                    .map(|(name, input)| (name.to_owned(), input))
                    .collect()
            })
            .collect();
        (
            Arc::new(Self {
                rounds: Mutex::new(queue),
                requests: requests.clone(),
            }),
            requests,
        )
    }

    fn push_turn(&self, batches: Vec<Vec<(&str, Value)>>) {
        let mut queue = self.rounds.lock().unwrap();
        for batch in batches {
            queue.push_back(
                batch
                    .into_iter()
                    .map(|(name, input)| (name.to_owned(), input))
                    .collect(),
            );
        }
    }
}

impl ModelDriver for CapturingScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.requests.lock().unwrap().push(request);
        let next = self.rounds.lock().unwrap().pop_front();
        let chunks = match next {
            Some(batch) if !batch.is_empty() => {
                let message_id = format!("calls-{}", uuid::Uuid::new_v4());
                let mut chunks = vec![Ok(ModelChunk::MessageStart {
                    message_id: message_id.clone(),
                })];
                for (idx, (name, input)) in batch.into_iter().enumerate() {
                    let id = format!("call-{idx}-{}", uuid::Uuid::new_v4());
                    chunks.push(Ok(ModelChunk::ToolStart {
                        id: id.clone(),
                        name: name.clone(),
                    }));
                    chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                        id,
                        name,
                        input: serde_json::from_value(input).unwrap_or_default(),
                    })));
                }
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::ToolUse,
                }));
                chunks
            }
            _ => {
                let message_id = format!("done-{}", uuid::Uuid::new_v4());
                vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::Text("done".into())),
                    Ok(ModelChunk::TextEnd),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::EndTurn,
                    }),
                ]
            }
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
    notices: Vec<Value>,
}

impl Client {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
            notices: Vec::new(),
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": 4, "clientKind": "other"}),
            )
            .await;
        assert!(hello.get("error").is_none(), "{hello}");
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let target_id = self.id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": target_id,
            "method": method,
            "params": params
        });
        self.stream
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let stream = &mut self.stream;
        let notices = &mut self.notices;
        tokio::time::timeout(Duration::from_secs(30), async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let message: Value = serde_json::from_str(&line).unwrap();
                if message.get("id") == Some(&json!(target_id)) {
                    return message;
                }
                notices.push(message);
            }
        })
        .await
        .expect("rpc timed out")
    }

    async fn next_notice(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        if let Some(pos) = self.notices.iter().position(&predicate) {
            return self.notices.remove(pos);
        }
        let stream = &mut self.stream;
        let notices = &mut self.notices;
        tokio::time::timeout(WAIT_TIMEOUT, async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let message: Value = serde_json::from_str(&line).unwrap();
                if predicate(&message) {
                    return message;
                }
                notices.push(message);
            }
        })
        .await
        .expect("timed out waiting for notice")
    }
}

async fn wait_fiber_active(view: &FiberView) {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return,
            FiberState::Failed => panic!("fiber failed: {:?}", snapshot.error),
            FiberState::Disposed => panic!("fiber disposed unexpectedly"),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for fiber");
        tokio::select! {
            changed = states.changed() => {
                changed.expect("watch closed");
            }
            _ = tokio::time::sleep(remaining) => panic!("timed out waiting for fiber"),
        }
    }
}

async fn mount_remote(
    server: &RunningServer,
    name: &str,
    root_dir: &Path,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    mount_remote_with_roots(server, name, vec![root_dir.to_path_buf()]).await
}

async fn mount_remote_with_roots(
    server: &RunningServer,
    name: &str,
    roots: Vec<PathBuf>,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let remote_home = roots
        .first()
        .and_then(|root| root.parent().map(Path::to_path_buf))
        .or_else(|| roots.first().cloned())
        .unwrap_or_else(|| PathBuf::from("/"));
    mount_remote_with_home(server, name, roots, remote_home).await
}

async fn mount_remote_with_home(
    server: &RunningServer,
    name: &str,
    roots: Vec<PathBuf>,
    remote_home: PathBuf,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let (kernel_ch, remote_ch) = memory::pair();
    let config = EndpointConfig::remote(name, roots, Some(remote_home)).expect("valid endpoint");
    let task = tokio::spawn(async move {
        serve_channel(config, remote_ch)
            .await
            .expect("remote endpoint exits cleanly");
    });
    let session_view = server.root().plugin(rutis_bridge::Session::new(kernel_ch));
    wait_fiber_active(&session_view).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote(name).unwrap();
    envs.wait_target(
        &target,
        &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote target mounted");
    (session_view, task)
}

async fn launch_server(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
) -> RunningServer {
    launch_server_with_defaults(
        home,
        model,
        shell_mode,
        dim_agent_runtime::SessionConfig {
            tools: None,
            ..Default::default()
        },
    )
    .await
}

async fn launch_server_with_defaults(
    home: &Home,
    model: Arc<dyn ModelDriver>,
    shell_mode: bool,
    session_defaults: dim_agent_runtime::SessionConfig,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.0.join("outputs"),
        },
        Default::default(),
    );
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_app_server::permission_rules::install(&mut builder);
    dim_app_server::session_grants::install(&mut builder);
    dim_agent_capabilities::file_access::install(&mut builder);
    let models = AimuxModels::from_config(
        serde_json::from_value::<ModelConfigFile>(json!({
            "defaultModel": {"providerId": "local", "modelId": "scripted"},
            "providers": [{
                "id": "local",
                "kind": "openai-compatible",
                "baseUrl": "http://127.0.0.1:1/v1",
                "models": [{
                    "id": "scripted",
                    "contextWindow": 128000,
                    "maxOutputTokens": 4096,
                    "config": {"maxTokens": 64}
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let tool_modes = if shell_mode {
        vec![ToolMode::Normal, ToolMode::Shell]
    } else {
        vec![ToolMode::Normal]
    };
    serve(
        builder,
        ServerConfig {
            unix_path: Some(home.0.join("server.sock")),
            websocket_address: None,
            target_home: Some(home.0.join("native")),
            platform_home: Some(home.0.join("user")),
            file_roots: vec![home.local_dir()],
            model_catalog: Some(Arc::new(models)),
            session_defaults,
            tool_modes,
            startup_timeout: Duration::from_secs(30),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn live_session(server: &RunningServer, id: &str) -> Session {
    server
        .agent()
        .unwrap()
        .sessions()
        .into_iter()
        .find(|session| session.id() == id)
        .unwrap()
}

fn tool_results(
    events: &[Arc<dim_agent_types::AgentEvent>],
) -> Vec<(String, bool, String, Option<Value>)> {
    let mut call_names = std::collections::HashMap::new();
    for event in events {
        if let EventKind::ToolCall(batch) = &event.kind {
            for call in &batch.calls {
                call_names.insert(call.id.clone(), call.name.clone());
            }
        }
    }
    events
        .iter()
        .flat_map(|event| match &event.kind {
            EventKind::ToolResult(batch) => batch
                .results
                .iter()
                .map(|entry| {
                    let text = match &entry.result.content {
                        ToolContent::Text(text) => text.clone(),
                        ToolContent::Blocks(blocks) => serde_json::to_string(blocks).unwrap(),
                    };
                    let name = call_names.get(&entry.call_id).cloned().unwrap_or_default();
                    let structured = entry
                        .result
                        .structured_content
                        .as_ref()
                        .map(|fields| serde_json::to_value(fields).unwrap());
                    (name, entry.result.is_error == Some(true), text, structured)
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

async fn run_turn(client: &mut Client, session_id: &str, text: &str) {
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": text}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_only_session_routes_tools_isolates_local_and_never_falls_back() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("secret.txt"), "TOP_SECRET_LOCAL").unwrap();
    std::fs::write(
        home.local_dir().join("AGENTS.md"),
        "LOCAL_SECRET_INSTRUCTION",
    )
    .unwrap();
    std::fs::write(home.worker_a().join("hello.txt"), "worker-a-v1").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_A_INSTRUCTION").unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "hello.txt"})),
            (
                "write",
                json!({"path": "created.txt", "content": "hello remote\nline 2\n"}),
            ),
        ],
        vec![
            (
                "edit",
                json!({"path": "created.txt", "oldText": "line 2", "newText": "line two"}),
            ),
            ("glob", json!({"pattern": "*.txt"})),
        ],
        vec![
            ("grep", json!({"pattern": "line two"})),
            ("exec", json!({"command": "pwd && cat created.txt"})),
            ("read", json!({"path": "secret.txt", "env": "local"})),
            ("exec", json!({"command": "echo nope", "env": "local"})),
        ],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (remote_view, remote_task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(env_state["result"]["defaultEnv"], "worker-a", "{env_state}");
    assert_eq!(env_state["result"]["envs"].as_array().unwrap().len(), 1);
    assert_eq!(env_state["result"]["envs"][0]["target"], "worker-a");
    assert_eq!(env_state["result"]["envs"][0]["online"], true);

    run_turn(&mut client, &session_id, "work on worker-a").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 8, "{results:?}");

    assert!(
        !results[0].1 && results[0].2.contains("worker-a-v1"),
        "{:?}",
        results[0]
    );
    assert!(!results[1].1, "{:?}", results[1]);
    assert!(!home.local_dir().join("created.txt").exists());
    assert_eq!(
        std::fs::read_to_string(home.worker_a().join("created.txt")).unwrap(),
        "hello remote\nline two\n"
    );
    assert!(!results[2].1, "{:?}", results[2]);
    assert!(
        !results[3].1 && results[3].2.contains("hello.txt") && results[3].2.contains("created.txt"),
        "{:?}",
        results[3]
    );
    assert!(
        !results[4].1 && results[4].2.contains("line two"),
        "{:?}",
        results[4]
    );
    assert!(
        !results[5].1
            && results[5].2.contains(home.worker_a().to_str().unwrap())
            && results[5].2.contains("line two"),
        "{:?}",
        results[5]
    );
    assert!(
        results[6].1
            && results[6].2.contains("not allowed")
            && results[6]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed")
            && !results[6].2.contains("TOP_SECRET_LOCAL"),
        "{:?}",
        results[6]
    );
    assert!(
        results[7].1
            && results[7].2.contains("not allowed")
            && results[7]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[7]
    );

    let request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    assert!(
        request_json.contains("<execution_environments default=\\\"worker-a\\\">"),
        "{request_json}"
    );
    assert!(
        request_json.contains("REMOTE_A_INSTRUCTION"),
        "{request_json}"
    );
    assert!(
        !request_json.contains("LOCAL_SECRET_INSTRUCTION"),
        "{request_json}"
    );

    let disposed = remote_view.dispose();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, disposed).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, remote_task).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker-a services did not unmount"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![
            ("read", json!({"path": "hello.txt"})),
            ("exec", json!({"command": "echo should-not-run-locally"})),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "try after disconnect").await;

    let all_events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let all_results = tool_results(&all_events);
    assert_eq!(all_results.len(), 10, "{all_results:?}");
    assert!(
        all_results[8].1
            && all_results[8].2.contains("offline")
            && all_results[8]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[8]
    );
    assert!(
        all_results[9].1
            && all_results[9].2.contains("offline")
            && all_results[9]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[9]
    );
    assert!(all_events.iter().any(|event| matches!(
        &event.kind,
        EventKind::TurnEnd(data) if matches!(data.outcome, TurnOutcome::Completed { .. })
    )));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_env_session_switches_persists_and_routes_shell_mode() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "i-am-local").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "i-am-worker-a").unwrap();
    std::fs::write(home.worker_b().join("who.txt"), "i-am-worker-b").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "who.txt"})),
            ("read", json!({"path": "who.txt", "env": "local"})),
            ("read", json!({"path": "who.txt", "env": "worker-b"})),
        ],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let (view_b, task_b) = mount_remote(&server, "worker-b", &home.worker_b()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let attach_b = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "makeDefault": true
            }),
        )
        .await;
    assert!(attach_b.get("error").is_none(), "{attach_b}");
    assert_eq!(attach_b["result"]["defaultEnv"], "worker-b");
    assert_eq!(attach_b["result"]["envs"].as_array().unwrap().len(), 3);

    let notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["defaultEnv"] == "worker-b"
        })
        .await;
    assert_eq!(notice["params"]["sessionId"], session_id);

    let set_local = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(set_local.get("error").is_none(), "{set_local}");
    assert_eq!(set_local["result"]["defaultEnv"], "local");

    let detach_b = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-b"}),
        )
        .await;
    assert!(detach_b.get("error").is_none(), "{detach_b}");
    assert_eq!(detach_b["result"]["envs"].as_array().unwrap().len(), 2);

    let detach_a = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detach_a.get("error").is_none(), "{detach_a}");
    let detach_last = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert_eq!(
        detach_last["error"]["data"]["appError"], "env_last_remaining",
        "{detach_last}"
    );

    let reattach_a = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "makeDefault": true
            }),
        )
        .await;
    assert!(reattach_a.get("error").is_none(), "{reattach_a}");

    let _ = client
        .rpc("session.detach", json!({"sessionId": session_id}))
        .await;
    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let (view_b, task_b) = mount_remote(&server, "worker-b", &home.worker_b()).await;
    let mut client = Client::connect(&server).await;

    let reloaded = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(reloaded.get("error").is_none(), "{reloaded}");
    assert_eq!(reloaded["result"]["defaultEnv"], "worker-a", "{reloaded}");
    let targets: Vec<&str> = reloaded["result"]["envs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["target"].as_str().unwrap())
        .collect();
    assert_eq!(targets, vec!["local", "worker-a"]);

    run_turn(&mut client, &session_id, "read from multiple envs").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("i-am-worker-a"),
        "{:?}",
        results[0]
    );
    assert!(
        !results[1].1 && results[1].2.contains("i-am-local"),
        "{:?}",
        results[1]
    );
    assert!(
        results[2].1
            && results[2].2.contains("not allowed")
            && results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[2]
    );

    model.push_turn(vec![
        vec![
            ("execute", json!({"command": "cat who.txt"})),
            ("execute", json!({"command": "cat who.txt", "env": "local"})),
        ],
        vec![],
    ]);
    let shell_session = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "toolMode": "shell",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let shell_sid = shell_session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{shell_session}"))
        .to_owned();
    run_turn(&mut client, &shell_sid, "run shell commands").await;
    let shell_events = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let shell_results = tool_results(&shell_events);
    assert_eq!(shell_results.len(), 2, "{shell_results:?}");
    assert!(
        !shell_results[0].1 && shell_results[0].2.contains("i-am-worker-a"),
        "{:?}",
        shell_results[0]
    );
    assert!(
        !shell_results[1].1 && shell_results[1].2.contains("i-am-local"),
        "{:?}",
        shell_results[1]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompt_reloads_instructions_shell_persists_remotely_and_corrupt_env_fails_closed() {
    let home = Home::new();
    let local_dir_2 = home.0.join("local-workspace-2");
    std::fs::create_dir_all(&local_dir_2).unwrap();
    let local_dir_2 = local_dir_2.canonicalize().unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_ONLY_INSTR_99").unwrap();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_ONLY_INSTR_77").unwrap();
    std::fs::write(local_dir_2.join("marker2.txt"), "second-local-dir").unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model.clone(), true).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "local",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &sid, "turn 1 on local").await;
    let turn1_msg_count = {
        let captured = requests.lock().unwrap();
        let req0 = serde_json::to_string(&captured[0]).unwrap();
        assert!(req0.contains("LOCAL_ONLY_INSTR_99"), "{req0}");
        captured[0].messages.len()
    };

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": sid, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &sid, "turn 2 immediately after dropping local").await;
    {
        let captured = requests.lock().unwrap();
        let delta = serde_json::to_string(&captured[1].messages[turn1_msg_count..]).unwrap();
        assert!(
            delta.contains("op=\\\"replace\\\"") && delta.contains("REMOTE_ONLY_INSTR_77"),
            "{delta}"
        );
        assert!(!delta.contains("LOCAL_ONLY_INSTR_99"), "{delta}");
    }

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let created_offline = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "local",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let offline_sid = created_offline["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created_offline}"))
        .to_owned();
    let detached_offline = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": offline_sid, "target": "local"}),
        )
        .await;
    assert!(
        detached_offline.get("error").is_none(),
        "{detached_offline}"
    );

    model.push_turn(vec![vec![]]);
    run_turn(&mut client, &offline_sid, "turn 1 with remote offline").await;
    {
        let captured = requests.lock().unwrap();
        let req2 = serde_json::to_string(&captured[2]).unwrap();
        assert!(
            req2.contains("dim/instructions/project") && req2.contains("op=\\\"revoke\\\""),
            "detaching local while remote is offline must revoke project instructions: {req2}"
        );
    }

    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    model.push_turn(vec![
        vec![(
            "execute",
            json!({"command": "export DIM_PERSIST_VAR=alive_42"}),
        )],
        vec![(
            "execute",
            json!({"command": "printf '%s' \"$DIM_PERSIST_VAR\""}),
        )],
        vec![(
            "execute",
            json!({"command": "sleep 0.2; echo bg-done", "runInBackground": true}),
        )],
        vec![("execute", json!({"command": "pwd", "env": "local"}))],
        vec![],
    ]);
    let shell_created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "toolMode": "shell",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let shell_sid = shell_created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{shell_created}"))
        .to_owned();
    run_turn(&mut client, &shell_sid, "remote persistent shell and bg").await;
    let shell_events = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let shell_results = tool_results(&shell_events);
    assert_eq!(shell_results.len(), 4, "{shell_results:?}");
    assert!(!shell_results[0].1, "{:?}", shell_results[0]);
    assert!(
        !shell_results[1].1 && shell_results[1].2.contains("alive_42"),
        "remote shell must preserve env across commands: {:?}",
        shell_results[1]
    );
    assert!(
        !shell_results[2].1
            && shell_results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["type"] == "started" && s["taskId"].is_string()),
        "remote execute must honor runInBackground: {:?}",
        shell_results[2]
    );
    assert!(
        !shell_results[3].1
            && shell_results[3]
                .2
                .contains(home.local_dir().to_str().unwrap()),
        "{:?}",
        shell_results[3]
    );

    let detach_local = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": shell_sid, "target": "local"}),
        )
        .await;
    assert!(detach_local.get("error").is_none(), "{detach_local}");
    let reattach_local = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": shell_sid, "target": "local", "cwd": local_dir_2}),
        )
        .await;
    assert!(reattach_local.get("error").is_none(), "{reattach_local}");

    model.push_turn(vec![
        vec![("execute", json!({"command": "pwd", "env": "local"}))],
        vec![],
    ]);
    run_turn(&mut client, &shell_sid, "local shell after cwd change").await;
    let after_reattach = chain_events(&live_session(&server, &shell_sid), "main", ..)
        .await
        .unwrap();
    let after_results = tool_results(&after_reattach);
    let last_pwd = after_results.last().unwrap();
    assert!(
        !last_pwd.1 && last_pwd.2.contains(local_dir_2.to_str().unwrap()),
        "local shell must switch to reattached cwd: {last_pwd:?}"
    );

    let read_before = client
        .rpc(
            "settings.read",
            json!({"source": "sandbox", "scope": "user"}),
        )
        .await;
    assert!(read_before.get("error").is_none(), "{read_before}");
    let rev0 = read_before["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated_sandbox = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev0,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "apiKey": "write-only-secret-token",
                        "template": "base"
                    }
                }
            }),
        )
        .await;
    assert!(updated_sandbox.get("error").is_none(), "{updated_sandbox}");
    assert!(
        updated_sandbox["result"]["document"]["e2b"]
            .get("apiKey")
            .is_none(),
        "settings.update must omit apiKey: {updated_sandbox}"
    );
    assert_eq!(
        updated_sandbox["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"])
    );
    let read_redacted = client
        .rpc(
            "settings.read",
            json!({"source": "sandbox", "scope": "user"}),
        )
        .await;
    assert!(
        read_redacted["result"]["document"]["e2b"]
            .get("apiKey")
            .is_none(),
        "settings.read must omit apiKey: {read_redacted}"
    );
    assert_eq!(
        read_redacted["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"])
    );
    let rev1 = read_redacted["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated_template = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev1,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "template": "custom-tpl"
                    }
                }
            }),
        )
        .await;
    assert!(
        updated_template.get("error").is_none(),
        "{updated_template}"
    );
    assert_eq!(
        updated_template["result"]["writeOnlySet"],
        json!(["/e2b/apiKey"]),
        "omitting apiKey must preserve existing key"
    );
    let rev2 = updated_template["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let cleared = client
        .rpc(
            "settings.update",
            json!({
                "source": "sandbox",
                "scope": "user",
                "expectedRevision": rev2,
                "document": {
                    "e2b": {
                        "apiUrl": "https://sandbox.example/e2b/api",
                        "apiKey": null,
                        "template": "custom-tpl"
                    }
                }
            }),
        )
        .await;
    assert!(cleared.get("error").is_none(), "{cleared}");
    assert!(
        cleared["result"].get("writeOnlySet").is_none(),
        "explicit null must clear stored apiKey: {cleared}"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    server.shutdown();
    server.join().await.unwrap();

    let db = rusqlite::Connection::open(home.0.join("native").join("dimcode.sqlite")).unwrap();
    let updated_rows = db
        .execute(
            "UPDATE agent_sessions SET config = json_set(config, '$.environments', json('{\"envs\":{},\"defaultEnv\":\"local\"}')) WHERE session_id = ?1",
            [&sid],
        )
        .unwrap();
    assert_eq!(updated_rows, 1);
    drop(db);

    model.push_turn(vec![vec![("read", json!({"path": "AGENTS.md"}))], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;

    let search = client
        .rpc(
            "session.files.search",
            json!({"sessionId": sid, "query": "AGENTS"}),
        )
        .await;
    assert!(
        search.get("error").is_some(),
        "corrupt persisted environments must fail closed on completion: {search}"
    );
    run_turn(&mut client, &sid, "read with corrupt env").await;
    let corrupt_events = chain_events(&live_session(&server, &sid), "main", ..)
        .await
        .unwrap();
    let corrupt_results = tool_results(&corrupt_events);
    let last_corrupt = corrupt_results.last().unwrap();
    assert!(
        last_corrupt.1 && !last_corrupt.2.contains("LOCAL_ONLY_INSTR_99"),
        "corrupt persisted environments must fail closed on tool calls: {last_corrupt:?}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_file_permission_facts_enforce_symlinks_system_paths_and_offline() {
    let home = Home::new();
    let outside_dir = home.0.join("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("secret.txt");
    std::fs::write(&outside_secret, "TOP_SECRET_OUTSIDE").unwrap();
    let outside_escape = outside_dir.join("escaped.txt");
    std::os::unix::fs::symlink(&outside_dir, home.worker_a().join("escape_dir")).unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "write",
            json!({"path": "local_ok.txt", "content": "in-local-workspace", "env": "local"}),
        )],
        vec![(
            "write",
            json!({"path": "escape_dir/escaped.txt", "content": "after-approval"}),
        )],
        vec![("read", json!({"path": outside_secret.to_str().unwrap()}))],
        vec![(
            "write",
            json!({"path": "/etc/dim-never-written-test", "content": "nope"}),
        )],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_roots(
        &server,
        "worker-a",
        vec![home.0.clone(), PathBuf::from("/etc")],
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "test remote facts"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let escape_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(escape_approval["params"]["call"]["name"], "write");
    assert_eq!(
        escape_approval["params"]["call"]["input"]["env"], "worker-a",
        "{escape_approval}"
    );
    assert!(
        escape_approval["params"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("escaped.txt"),
        "{escape_approval}"
    );
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": escape_approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let read_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(read_approval["params"]["call"]["name"], "read");
    assert_eq!(
        read_approval["params"]["call"]["input"]["env"], "worker-a",
        "{read_approval}"
    );
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": read_approval["params"]["requestId"],
                "decision": "deny"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "system path write and local workspace write must not prompt: {:?}",
        client.notices
    );
    assert_eq!(
        std::fs::read_to_string(home.local_dir().join("local_ok.txt")).unwrap(),
        "in-local-workspace"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_escape).unwrap(),
        "after-approval"
    );

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(!results[1].1, "{:?}", results[1]);
    assert!(
        results[2].1 && !results[2].2.contains("TOP_SECRET_OUTSIDE"),
        "{:?}",
        results[2]
    );
    assert!(
        results[3].1 && results[3].2.contains("system path"),
        "{:?}",
        results[3]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![("exec", json!({"command": "echo offline"}))],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "exec while offline").await;

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "offline remote exec must reject with env_offline without prompting: {:?}",
        client.notices
    );
    let all_events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let all_results = tool_results(&all_events);
    assert_eq!(all_results.len(), 5, "{all_results:?}");
    assert!(
        all_results[4].1
            && all_results[4]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_offline"),
        "{:?}",
        all_results[4]
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_locks_target_across_default_switch_and_rejects_remount_or_detach() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "local-only").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "worker-a-gen1").unwrap();
    std::fs::write(home.worker_b().join("who.txt"), "worker-a-gen2").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![],
    ]);

    let server = launch_server(&home, model.clone(), false).await;
    let (view_a1, task_a1) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "implicit target"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let first_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(first_approval["params"]["call"]["input"]["env"], "worker-a");
    let first_id = first_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");

    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": first_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("worker-a-gen1"),
        "switching defaultEnv while pending must not redirect approved call: {:?}",
        results[0]
    );

    let switched_back = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(switched_back.get("error").is_none(), "{switched_back}");

    model.push_turn(vec![
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "remount pending"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let second_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let second_id = second_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a1.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a1).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-a").unwrap())
        .is_empty()
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_b()).await;

    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": second_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results[1].1
            && results[1].2.contains("replaced while approval was pending")
            && !results[1].2.contains("worker-a-gen2"),
        "remounted same-name target must reject stale approval: {:?}",
        results[1]
    );

    model.push_turn(vec![
        vec![("exec", json!({"command": "echo blank", "env": "   "}))],
        vec![],
    ]);
    client.notices.clear();
    run_turn(&mut client, &session_id, "blank env rejected").await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "blank env must fail closed without prompting: {:?}",
        client.notices
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        results[2].1
            && results[2]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "blank env must fail with env_not_allowed: {:?}",
        results[2]
    );

    model.push_turn(vec![
        vec![
            (
                "exec",
                json!({"command": "echo first-local", "env": "local"}),
            ),
            ("exec", json!({"command": "cat who.txt", "env": "worker-a"})),
        ],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued barrier check"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval_a = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval_b = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let (local_id, remote_id) = if approval_a["params"]["call"]["input"]["env"] == "local" {
        (
            approval_a["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
            approval_b["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    } else {
        (
            approval_b["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
            approval_a["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    };
    let allow_queued = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": remote_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow_queued.get("error").is_none(), "{allow_queued}");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    let allow_first = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": local_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow_first.get("error").is_none(), "{allow_first}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 5, "{results:?}");
    assert!(
        !results[3].1 && results[3].2.contains("first-local"),
        "first call executes on local: {:?}",
        results[3]
    );
    assert!(
        results[4].1
            && results[4].2.contains("not allowed")
            && !results[4].2.contains("worker-a-gen2"),
        "queued call waiting on barrier must reject after env detach: {:?}",
        results[4]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn local_shell_queue_rejects_cwd_update_and_local_detach() {
    let home = Home::new();
    let workspace_a = home.local_dir();
    let workspace_b = home.0.join("local-b");
    std::fs::create_dir_all(&workspace_b).unwrap();
    std::fs::write(workspace_a.join("marker.txt"), "workspace-a\n").unwrap();
    std::fs::write(workspace_b.join("marker.txt"), "workspace-b\n").unwrap();
    std::fs::write(home.worker_a().join("marker.txt"), "worker-a\n").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": workspace_a.to_str().unwrap(),
                "toolMode": "shell",
                "envs": [
                    { "target": "local", "cwd": workspace_a.to_str().unwrap() },
                    { "target": "worker-a", "cwd": home.worker_a().to_str().unwrap() }
                ],
                "defaultEnv": "local",
                "permissionPolicy": { "preset": "workspace-write" }
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let shell = live_session(&server, &session_id)
        .line("main")
        .and_then(|owner| owner.service::<ShellSession>())
        .expect("main branch ShellSession");

    let started1 = workspace_a.join(".started1");
    let gate1 = workspace_a.join(".gate1");
    let ran_in_b = workspace_b.join("ran-in-b");
    let shell_blocker1 = shell.clone();
    let started1_path = started1.clone();
    let gate1_path = gate1.clone();
    let blocker1 = tokio::spawn(async move {
        shell_blocker1
            .run_command(ShellCommandRequest {
                command: format!(
                    "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done; echo blocker1",
                    started1_path.display(),
                    gate1_path.display()
                ),
                title: Some("Block queue for cwd update".into()),
                context: CallContext {
                    turn_id: "blocker-turn-1".into(),
                    request_id: "blocker-req-1".into(),
                    call_id: "blocker-call-1".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: Some("local".into()),
                expected_cwd: None,
            })
            .await
            .unwrap()
    });
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !started1.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "blocker1 did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![(
            "execute",
            json!({
                "command": format!("cat marker.txt && touch '{}'", ran_in_b.display()),
                "title": "Read marker in workspace A"
            }),
        )],
        vec![],
    ]);
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued cwd update"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval1 = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval1_id = approval1["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let allow1 = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval1_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow1.get("error").is_none(), "{allow1}");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let updated = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "local",
                "cwd": workspace_b.to_str().unwrap(),
                "makeDefault": true
            }),
        )
        .await;
    assert!(updated.get("error").is_none(), "{updated}");

    std::fs::write(&gate1, "go").unwrap();
    let b1 = tokio::time::timeout(WAIT_TIMEOUT, blocker1)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(b1.is_error, Some(true), "{b1:?}");
    let idle1 = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle1.get("error").is_none(), "{idle1}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(
        results[0].1
            && results[0].2.contains("changed after approval")
            && !results[0].2.contains("workspace-b"),
        "queued local execute must fail closed after cwd update: {:?}",
        results[0]
    );
    assert!(
        !ran_in_b.exists(),
        "approved command for workspace A must not execute in workspace B"
    );

    let started2 = workspace_b.join(".started2");
    let gate2 = workspace_b.join(".gate2");
    let ran_detached = workspace_b.join("ran-detached");
    let shell_blocker2 = shell.clone();
    let started2_path = started2.clone();
    let gate2_path = gate2.clone();
    let blocker2 = tokio::spawn(async move {
        shell_blocker2
            .run_command(ShellCommandRequest {
                command: format!(
                    "touch '{}' && while [ ! -f '{}' ]; do sleep 0.05; done; echo blocker2",
                    started2_path.display(),
                    gate2_path.display()
                ),
                title: Some("Block queue for local detach".into()),
                context: CallContext {
                    turn_id: "blocker-turn-2".into(),
                    request_id: "blocker-req-2".into(),
                    call_id: "blocker-call-2".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: Some("local".into()),
                expected_cwd: None,
            })
            .await
            .unwrap()
    });
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !started2.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "blocker2 did not start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    model.push_turn(vec![
        vec![(
            "execute",
            json!({
                "command": format!("cat marker.txt && touch '{}'", ran_detached.display()),
                "title": "Read marker before local detach",
                "env": "local"
            }),
        )],
        vec![],
    ]);
    let submitted2 = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "queued local detach"}),
        )
        .await;
    assert!(submitted2.get("error").is_none(), "{submitted2}");
    let approval2 = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    let approval2_id = approval2["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let allow2 = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval2_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(allow2.get("error").is_none(), "{allow2}");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "local"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");

    std::fs::write(&gate2, "go").unwrap();
    let b2 = tokio::time::timeout(WAIT_TIMEOUT, blocker2)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(b2.is_error, Some(true), "{b2:?}");
    let idle2 = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle2.get("error").is_none(), "{idle2}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results[1].1
            && results[1]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed")
            && !results[1].2.contains("workspace-a")
            && !results[1].2.contains("workspace-b"),
        "queued local execute must fail closed after local detach: {:?}",
        results[1]
    );
    assert!(
        !ran_detached.exists(),
        "approved local command must not fall back to session cwd after local detach"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_requests_carry_target_env_and_respect_workspace_write_on_remote() {
    let home = Home::new();
    std::fs::write(home.local_dir().join("who.txt"), "local-file").unwrap();
    std::fs::write(home.worker_a().join("who.txt"), "worker-a-file").unwrap();

    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "write",
            json!({"path": "remote_ok.txt", "content": "written-in-workspace"}),
        )],
        vec![("exec", json!({"command": "cat who.txt"}))],
        vec![("exec", json!({"command": "cat who.txt", "env": "local"}))],
        vec![(
            "exec",
            json!({"command": "echo forbidden", "env": "worker-b"}),
        )],
        vec![],
    ]);

    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "run approvals"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let first_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(first_approval["params"]["call"]["name"], "exec");
    assert_eq!(
        first_approval["params"]["env"], "worker-a",
        "{first_approval}"
    );
    let first_id = first_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": first_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let second_approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(second_approval["params"]["call"]["name"], "exec");
    assert_eq!(
        second_approval["params"]["env"], "local",
        "{second_approval}"
    );
    let second_id = second_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": second_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");

    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "disallowed env must not trigger approval: {:?}",
        client.notices
    );

    assert_eq!(
        std::fs::read_to_string(home.worker_a().join("remote_ok.txt")).unwrap(),
        "written-in-workspace"
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let approval_envs: Vec<Option<String>> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ApprovalRequest(data) => Some(data.env.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        approval_envs,
        vec![Some("worker-a".to_owned()), Some("local".to_owned())]
    );
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(
        !results[1].1 && results[1].2.contains("worker-a-file"),
        "{:?}",
        results[1]
    );
    assert!(
        !results[2].1 && results[2].2.contains("local-file"),
        "{:?}",
        results[2]
    );
    assert!(
        results[3].1
            && results[3].2.contains("not allowed")
            && results[3]
                .3
                .as_ref()
                .is_some_and(|s| s["code"] == "env_not_allowed"),
        "{:?}",
        results[3]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_environment_disconnect_and_reconnect_broadcast_session_notices() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "worker-a"],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let events_before = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let seq_before = events_before.len();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;

    let offline_notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == false)
                    })
        })
        .await;
    assert_eq!(offline_notice["params"]["sessionId"], session_id);

    let (view_a2, task_a2) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let online_notice = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter().any(|entry| {
                            entry["target"] == "worker-a"
                                && entry["online"] == true
                                && entry.get("manifest").is_some()
                        })
                    })
        })
        .await;
    assert_eq!(online_notice["params"]["sessionId"], session_id);

    let seq_after = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        seq_after, seq_before,
        "live environment online/offline notices must not write Timeline events"
    );

    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a2).await;
    let (view_a3, task_a3) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let rapid_offline = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == false)
                    })
        })
        .await;
    assert_eq!(rapid_offline["params"]["sessionId"], session_id);
    let rapid_online = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| {
                        envs.iter()
                            .any(|entry| entry["target"] == "worker-a" && entry["online"] == true)
                    })
        })
        .await;
    assert_eq!(rapid_online["params"]["sessionId"], session_id);

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let _ = client
        .next_notice(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| !envs.iter().any(|entry| entry["target"] == "worker-a"))
        })
        .await;
    client.notices.clear();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a3.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a3).await;
    let (view_a4, task_a4) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client.notices.iter().any(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["kind"] == "environments"
        }),
        "detached target must not trigger availability notices: {:?}",
        client.notices
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a4.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a4).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_describe_does_not_block_detach_and_failed_describe_matches_snapshot() {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use tokio::sync::Notify;

    struct DummyService;
    impl HostDispatch for DummyService {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct DropNotify(Arc<Notify>);
    impl Drop for DropNotify {
        fn drop(&mut self) {
            self.0.notify_waiters();
        }
    }

    struct StalledDescribe {
        target: &'static str,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        dropped: Arc<Notify>,
    }
    impl HostDispatch for StalledDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            let entered = self.entered.clone();
            let release = self.release.clone();
            let dropped = self.dropped.clone();
            Ok(BridgeValue::cancellable_future(async move {
                let _guard = DropNotify(dropped);
                entered.notify_waiters();
                release.notified().await;
                Ok(BridgeValue::from(json!({
                    "target": target,
                    "os": "linux",
                    "arch": "x86_64",
                    "home": format!("/srv/{target}"),
                    "roots": [format!("/srv/{target}")],
                    "services": ["fsHost", "hostPlatform"]
                })))
            }))
        }
    }

    struct StalledEnvPlugin {
        target: &'static str,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        dropped: Arc<Notify>,
    }
    impl rutis::host::DynPlugin for StalledEnvPlugin {
        fn name(&self) -> &str {
            "stalled-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let entered = self.entered.clone();
            let release = self.release.clone();
            let dropped = self.dropped.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fsHost@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(StalledDescribe {
                        target,
                        entered,
                        release,
                        dropped,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    struct RecoverableDescribe {
        target: &'static str,
        fail: Arc<std::sync::atomic::AtomicBool>,
        slow_once: Arc<std::sync::atomic::AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
        describe_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl HostDispatch for RecoverableDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            self.describe_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let slow = self
                .slow_once
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            let fail = self.fail.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Ok(BridgeValue::cancellable_future(async move {
                if slow {
                    slow_entered.notify_waiters();
                    slow_release.notified().await;
                }
                if fail.load(std::sync::atomic::Ordering::SeqCst) {
                    Err(BridgeError::value("describe failed"))
                } else {
                    Ok(BridgeValue::from(json!({
                        "target": target,
                        "os": "linux",
                        "arch": "x86_64",
                        "home": format!("/srv/{target}"),
                        "roots": [format!("/srv/{target}")],
                        "services": ["fsHost", "hostPlatform"]
                    })))
                }
            }))
        }
    }

    struct RecoverableEnvPlugin {
        target: &'static str,
        fail: Arc<std::sync::atomic::AtomicBool>,
        slow_once: Arc<std::sync::atomic::AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
        describe_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl rutis::host::DynPlugin for RecoverableEnvPlugin {
        fn name(&self) -> &str {
            "recoverable-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let fail = self.fail.clone();
            let slow_once = self.slow_once.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            let describe_calls = self.describe_calls.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fsHost@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(RecoverableDescribe {
                        target,
                        fail,
                        slow_once,
                        slow_entered,
                        slow_release,
                        describe_calls,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    fn notice_target_online(msg: &Value, target: &str) -> Option<bool> {
        if msg["method"] != "session.notice"
            || msg["params"]["source"] != "SessionEnvironments"
            || msg["params"]["kind"] != "environments"
        {
            return None;
        }
        msg["params"]["data"]["envs"]
            .as_array()?
            .iter()
            .find(|entry| entry["target"] == target)?["online"]
            .as_bool()
    }

    fn reply_target_online(reply: &Value, target: &str) -> bool {
        reply["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["target"] == target)
            .unwrap()["online"]
            .as_bool()
            .unwrap()
    }

    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    {"target": "local"},
                    {"target": "stalled", "cwd": "/srv/stalled"},
                    {"target": "beta", "cwd": home.worker_b()},
                    {"target": "failing", "cwd": "/srv/failing"},
                    {"target": "parked", "cwd": "/srv/parked"}
                ],
                "defaultEnv": "local"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let mut client_y = Client::connect(&server).await;
    let attached_y = client_y
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached_y.get("error").is_none(), "{attached_y}");
    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let events_before = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();

    let root = server.root();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let entered_wait = entered.notified();
    tokio::pin!(entered_wait);
    entered_wait.as_mut().enable();
    let dropped_wait = dropped.notified();
    tokio::pin!(dropped_wait);
    dropped_wait.as_mut().enable();
    let stalled_plugin = root.plugin(StalledEnvPlugin {
        target: "stalled",
        entered: entered.clone(),
        release: release.clone(),
        dropped: dropped.clone(),
    });
    wait_fiber_active(&stalled_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, entered_wait)
        .await
        .expect("registry entered stalled describe");

    client.notices.clear();
    let (beta_view_1, beta_task_1) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_online_notice = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&beta_online_notice, "stalled"),
        Some(false),
        "stalled target must not report online while describe is pending: {beta_online_notice}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_1.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_1).await;
    let beta_offline_notice = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&beta_offline_notice, "stalled"),
        Some(false),
        "beta offline must arrive while stalled describe remains pending: {beta_offline_notice}"
    );

    let events_after_beta = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        events_before, events_after_beta,
        "availability transitions while stalled must not write to Timeline"
    );

    let detach_start = tokio::time::Instant::now();
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "stalled"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    assert!(
        detach_start.elapsed() < Duration::from_secs(1),
        "detach must not block on stalled describe: {:?}",
        detach_start.elapsed()
    );
    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, stalled_plugin.dispose()).await;
    tokio::time::timeout(Duration::from_secs(2), dropped_wait)
        .await
        .expect("unmounting stalled target must interrupt its pending describe");
    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client.notices.iter().any(|msg| {
            msg["method"] == "session.notice"
                && msg["params"]["source"] == "SessionEnvironments"
                && msg["params"]["data"]["envs"]
                    .as_array()
                    .is_some_and(|envs| envs.iter().any(|entry| entry["target"] == "stalled"))
        }),
        "detached target must not reappear after stalled describe settles: {:?}",
        client.notices
    );

    let _ = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    let events_after_detach = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();

    let (beta_view_2, beta_task_2) = mount_remote(&server, "beta", &home.worker_b()).await;
    let _ = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    client.notices.clear();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_2.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_2).await;
    let (beta_view_3, beta_task_3) = mount_remote(&server, "beta", &home.worker_b()).await;
    let flip1 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    let flip2 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(
        (
            notice_target_online(&flip1, "beta"),
            notice_target_online(&flip2, "beta")
        ),
        (Some(false), Some(true)),
        "rapid offline then online flips must arrive in order: flip1={flip1}, flip2={flip2}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_3.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_3).await;
    let beta_off_3 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(notice_target_online(&beta_off_3, "beta"), Some(false));

    client.notices.clear();
    let (beta_view_4, beta_task_4) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_on_4 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_4.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_4).await;
    let beta_off_4 = client
        .next_notice(|msg| notice_target_online(msg, "beta").is_some())
        .await;
    assert_eq!(
        (
            notice_target_online(&beta_on_4, "beta"),
            notice_target_online(&beta_off_4, "beta")
        ),
        (Some(true), Some(false)),
        "ready online then offline must emit [true, false] in order"
    );

    let envs_registry = root
        .get::<dim_app_server::environment::ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");
    let failing_target = MountTarget::remote("failing").unwrap();
    let parked_target = MountTarget::remote("parked").unwrap();

    client.notices.clear();
    let fail_describe = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let slow_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_entered = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let describe_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failing_plugin = root.plugin(RecoverableEnvPlugin {
        target: "failing",
        fail: fail_describe.clone(),
        slow_once: slow_once.clone(),
        slow_entered: slow_entered.clone(),
        slow_release: slow_release.clone(),
        describe_calls: describe_calls.clone(),
    });
    wait_fiber_active(&failing_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs_registry.is_unhealthy(&failing_target) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("failing target reaches Unhealthy after initial describe error");
    let snapshot = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !reply_target_online(&snapshot, "failing"),
        "failed describe must stay offline in snapshot: {snapshot}"
    );
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing").is_some()),
        "failed initial describe must not emit online or offline notice: {:?}",
        client.notices
    );

    fail_describe.store(false, std::sync::atomic::Ordering::SeqCst);
    let recovered = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        reply_target_online(&recovered, "failing"),
        "recovered describe must report online: {recovered}"
    );
    let recovered_notice = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&recovered_notice, "failing"),
        Some(true)
    );

    client.notices.clear();
    let (beta_view_5, beta_task_5) = mount_remote(&server, "beta", &home.worker_b()).await;
    let beta_on_5 = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&beta_on_5, "failing"),
        Some(true),
        "unrelated online notice must preserve Ready target readiness: {beta_on_5}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_view_5.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, beta_task_5).await;
    let beta_off_5 = client
        .next_notice(|msg| notice_target_online(msg, "beta") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&beta_off_5, "failing"),
        Some(true),
        "unrelated offline notice must preserve Ready target readiness: {beta_off_5}"
    );

    let calls_before_cached_reads = describe_calls.load(std::sync::atomic::Ordering::SeqCst);
    fail_describe.store(true, std::sync::atomic::Ordering::SeqCst);
    let cached_y = client_y
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        reply_target_online(&cached_y, "failing"),
        "Ready mount generation must reuse cached manifest without re-probing: {cached_y}"
    );
    assert_eq!(
        describe_calls.load(std::sync::atomic::Ordering::SeqCst),
        calls_before_cached_reads,
        "session.env.get must not invoke describe again for an already Ready target"
    );

    client.notices.clear();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, failing_plugin.dispose()).await;
    let failing_offline = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&failing_offline, "failing"),
        Some(false),
        "unmounting Ready target must deliver offline notice"
    );

    client.notices.clear();
    fail_describe.store(false, std::sync::atomic::Ordering::SeqCst);
    let control_wait = slow_entered.notified();
    tokio::pin!(control_wait);
    control_wait.as_mut().enable();
    slow_once.store(true, std::sync::atomic::Ordering::SeqCst);
    let failing_plugin_control = root.plugin(RecoverableEnvPlugin {
        target: "failing",
        fail: fail_describe.clone(),
        slow_once: slow_once.clone(),
        slow_entered: slow_entered.clone(),
        slow_release: slow_release.clone(),
        describe_calls: describe_calls.clone(),
    });
    wait_fiber_active(&failing_plugin_control).await;
    tokio::time::timeout(WAIT_TIMEOUT, control_wait)
        .await
        .expect("control probe entered pending describe");
    let while_probing = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !reply_target_online(&while_probing, "failing"),
        "Probing target must report offline until Ready: {while_probing}"
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, failing_plugin_control.dispose()).await;
    slow_release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing").is_some()),
        "unready Probing target unmounted before Ready must stay suppressed: {:?}",
        client.notices
    );

    let parked_fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let parked_slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let parked_entered = Arc::new(Notify::new());
    let parked_release = Arc::new(Notify::new());
    let parked_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let parked_plugin = root.plugin(RecoverableEnvPlugin {
        target: "parked",
        fail: parked_fail.clone(),
        slow_once: parked_slow.clone(),
        slow_entered: parked_entered.clone(),
        slow_release: parked_release.clone(),
        describe_calls: parked_calls.clone(),
    });
    wait_fiber_active(&parked_plugin).await;
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs_registry.is_unhealthy(&parked_target) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parked target reaches Unhealthy");

    client.notices.clear();
    let pending_wait = slow_entered.notified();
    tokio::pin!(pending_wait);
    pending_wait.as_mut().enable();
    slow_once.store(true, std::sync::atomic::Ordering::SeqCst);
    let failing_plugin_pending = root.plugin(RecoverableEnvPlugin {
        target: "failing",
        fail: fail_describe.clone(),
        slow_once: slow_once.clone(),
        slow_entered: slow_entered.clone(),
        slow_release: slow_release.clone(),
        describe_calls: describe_calls.clone(),
    });
    wait_fiber_active(&failing_plugin_pending).await;
    tokio::time::timeout(WAIT_TIMEOUT, pending_wait)
        .await
        .expect("pending probe entered describe");

    let parked_get_wait = parked_entered.notified();
    tokio::pin!(parked_get_wait);
    parked_get_wait.as_mut().enable();
    parked_fail.store(false, std::sync::atomic::Ordering::SeqCst);
    parked_slow.store(true, std::sync::atomic::Ordering::SeqCst);
    let sid_y = session_id.clone();
    let parked_get = tokio::spawn(async move {
        let reply = client_y
            .rpc("session.env.get", json!({"sessionId": sid_y}))
            .await;
        (client_y, reply)
    });
    tokio::time::timeout(WAIT_TIMEOUT, parked_get_wait)
        .await
        .expect("client_y get parked on parked target refresh");

    slow_release.notify_waiters();
    let ready_while_parked = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(true))
        .await;
    assert_eq!(
        notice_target_online(&ready_while_parked, "failing"),
        Some(true)
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, failing_plugin_pending.dispose()).await;
    let offline_while_parked = client
        .next_notice(|msg| notice_target_online(msg, "failing") == Some(false))
        .await;
    assert_eq!(
        notice_target_online(&offline_while_parked, "failing"),
        Some(false),
        "disconnect during parked get must emit offline notice exactly once"
    );

    parked_release.notify_waiters();
    let (mut client_y, parked_reply) = tokio::time::timeout(WAIT_TIMEOUT, parked_get)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !reply_target_online(&parked_reply, "failing"),
        "parked get resuming after disconnect must never paint disconnected target online: {parked_reply}"
    );
    assert!(
        reply_target_online(&parked_reply, "parked"),
        "parked target recovered during get: {parked_reply}"
    );
    let _ = client_y
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        !client
            .notices
            .iter()
            .any(|msg| notice_target_online(msg, "failing") == Some(false)),
        "disconnect must reach client exactly once: {:?}",
        client.notices
    );
    let _ = tokio::time::timeout(WAIT_TIMEOUT, parked_plugin.dispose()).await;

    let events_after = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap()
        .len();
    assert_eq!(
        events_after_detach, events_after,
        "availability notices must not write to Timeline"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_tool_outputs_offload_attribute_page_and_enforce_owned_permissions() {
    let home = Home::new();
    let remote_a_home = home.0.join("remote-a-home");
    let remote_a_work = remote_a_home.join("work");
    std::fs::create_dir_all(&remote_a_work).unwrap();
    let padding = "x".repeat(980);
    let mut huge = String::with_capacity(18_000 * 1024);
    for line in 1..=18_000 {
        huge.push_str(&format!("remote-huge-line-{line:04}-{padding}\n"));
    }
    assert!(
        huge.len() as u64 > dim_agent_capabilities::file_storage::MAX_STAGED_SESSION_FILE_BYTES
    );
    std::fs::write(remote_a_work.join("huge.txt"), &huge).unwrap();

    let (model, requests) =
        CapturingScriptedModel::new(vec![vec![("read", json!({"path": "huge.txt"}))], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![remote_a_work.clone()],
        remote_a_home.clone(),
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["exec"]
                }
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "read huge remote file").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(!results[0].1, "{:?}", results[0]);
    assert!(
        results[0].2.contains("Env: worker-a") && results[0].2.contains("Full output:"),
        "{:?}",
        results[0]
    );
    let read_structured = results[0].3.as_ref().expect("read structuredContent");
    assert_eq!(read_structured["env"], "worker-a", "{read_structured}");
    let read_output_path = read_structured["outputPath"]
        .as_str()
        .expect("read offload outputPath")
        .to_owned();
    let expected_remote_files = remote_a_home.join(".dim").join("session-files");
    assert!(
        Path::new(&read_output_path).starts_with(&expected_remote_files),
        "remote read offload must live under worker-a home, got {read_output_path}"
    );
    assert!(
        !home.0.join("outputs").exists()
            || std::fs::read_dir(home.0.join("outputs"))
                .unwrap()
                .next()
                .is_none(),
        "App Server local outputs directory must remain empty for remote read offload"
    );

    model.push_turn(vec![
        vec![
            (
                "read",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 5
                }),
            ),
            (
                "write",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "content": "tampered"
                }),
            ),
            (
                "exec",
                json!({
                    "command": "sh -c 'i=0; while [ $i -lt 700 ]; do printf \"exec-line-%04d-0123456789abcdef0123456789abcdef\\n\" \"$i\"; i=$((i+1)); done'"
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(
        &mut client,
        &session_id,
        "verify read offload and large exec",
    )
    .await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(
        !results[1].1 && results[1].2.contains("remote-huge-line-0001"),
        "reading remote read-offload must succeed without approval: {:?}",
        results[1]
    );
    assert!(
        results[2].1 && results[2].2.contains("session-owned"),
        "writing to remote read-offload must be denied as session-owned: {:?}",
        results[2]
    );
    assert!(!results[3].1, "{:?}", results[3]);
    assert!(
        results[3].2.contains("Env: worker-a") && results[3].2.contains("Output saved to:"),
        "large remote exec output must carry Env attribution: {:?}",
        results[3]
    );
    let exec_structured = results[3].3.as_ref().expect("exec structuredContent");
    assert_eq!(exec_structured["env"], "worker-a", "{exec_structured}");
    let exec_output_path = exec_structured["outputPath"]
        .as_str()
        .expect("exec outputPath")
        .to_owned();
    let expected_remote_exec = remote_a_home.join(".dim").join("exec");
    assert!(
        Path::new(&exec_output_path).starts_with(&expected_remote_exec),
        "remote exec output must live under worker-a home, got {exec_output_path}"
    );

    model.push_turn(vec![
        vec![
            (
                "read",
                json!({
                    "path": exec_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 5
                }),
            ),
            (
                "write",
                json!({
                    "path": exec_output_path,
                    "env": "worker-a",
                    "content": "tampered"
                }),
            ),
            (
                "exec",
                json!({
                    "command": "sleep 0.2 && printf 'bg-line-1\\nbg-line-2\\nbg-line-3\\n'",
                    "runInBackground": true
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "verify exec owned and background").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 7, "{results:?}");
    assert!(
        !results[4].1 && results[4].2.contains("exec-line-0000"),
        "reading remote exec output must succeed without approval: {:?}",
        results[4]
    );
    assert!(
        results[5].1 && results[5].2.contains("session-owned"),
        "writing to remote exec output must be denied as session-owned: {:?}",
        results[5]
    );
    assert!(
        !results[6].1 && results[6].2.contains("Env: worker-a"),
        "background remote exec handle must carry Env attribution: {:?}",
        results[6]
    );
    let bg_task_id = results[6]
        .3
        .as_ref()
        .and_then(|fields| fields["taskId"].as_str())
        .expect("background taskId")
        .to_owned();
    assert_eq!(results[6].3.as_ref().unwrap()["env"], "worker-a");

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let current_events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let bg_ended = current_events.iter().any(|event| {
            matches!(
                &event.kind,
                EventKind::ExecEnded(data) if data.task_id == bg_task_id
            )
        });
        let wake_seen = {
            let captured = requests.lock().unwrap();
            captured.iter().any(|req| {
                let serialized = serde_json::to_string(&**req).unwrap();
                serialized.contains("<dim-notification") && serialized.contains(&bg_task_id)
            })
        };
        if bg_ended && wake_seen {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for remote background exec wake"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let started_env = events.iter().find_map(|event| match &event.kind {
        EventKind::ExecStarted(data) if data.task_id == bg_task_id => data.env.clone(),
        _ => None,
    });
    assert_eq!(
        started_env.as_deref(),
        Some("worker-a"),
        "ExecStartedData.env must persist remote target"
    );

    let wake_request_json = {
        let captured = requests.lock().unwrap();
        captured
            .iter()
            .rev()
            .map(|req| serde_json::to_string(&**req).unwrap())
            .find(|text| text.contains("<dim-notification") && text.contains(&bg_task_id))
            .expect("captured wake request")
    };
    assert!(
        wake_request_json.contains("env=\\\"worker-a\\\"")
            && wake_request_json.contains("Env: worker-a")
            && wake_request_json.contains("Output: "),
        "wake notification must attribute env and output path: {wake_request_json}"
    );

    let page = client
        .rpc(
            "session.exec.output.page",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "taskId": bg_task_id,
                "cursor": 0,
                "limit": 4096
            }),
        )
        .await;
    assert!(page.get("error").is_none(), "{page}");
    assert_eq!(
        page["result"]["text"], "bg-line-1\nbg-line-2\nbg-line-3\n",
        "{page}"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();

    let (restarted_model, _) = CapturingScriptedModel::new(vec![
        vec![
            (
                "read",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "offset": 1,
                    "limit": 3
                }),
            ),
            (
                "write",
                json!({
                    "path": read_output_path,
                    "env": "worker-a",
                    "content": "tamper-after-restart"
                }),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, restarted_model, false).await;
    let (view_a, task_a) =
        mount_remote_with_home(&server, "worker-a", vec![remote_a_work], remote_a_home).await;
    let mut client = Client::connect(&server).await;

    run_turn(
        &mut client,
        &session_id,
        "verify owned parity after restart",
    )
    .await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let tail = &results[results.len() - 2..];
    assert!(
        !tail[0].1 && tail[0].2.contains("remote-huge-line-0001"),
        "manifest-home fallback must allow reading remote session-owned file after restart: {:?}",
        tail[0]
    );
    assert!(
        tail[1].1 && tail[1].2.contains("session-owned"),
        "manifest-home fallback must deny writing remote session-owned file after restart: {:?}",
        tail[1]
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_session_files_auto_stage_rewrite_and_never_leak_local_paths() {
    let home = Home::new();
    let remote_a_home = home.0.join("remote-a-home");
    let remote_a_work = remote_a_home.join("work");
    let remote_b_home = home.0.join("remote-b-home");
    let remote_b_work = remote_b_home.join("work");
    std::fs::create_dir_all(&remote_a_work).unwrap();
    std::fs::create_dir_all(&remote_b_work).unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view_a, task_a) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![remote_a_work],
        remote_a_home.clone(),
    )
    .await;
    let (view_b, task_b) = mount_remote_with_home(
        &server,
        "worker-b",
        vec![remote_b_work],
        remote_b_home.clone(),
    )
    .await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let paste_content = "secret-paste-line-1\nsecret-paste-line-2\n";
    let put_paste = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste_content}),
        )
        .await;
    assert!(put_paste.get("error").is_none(), "{put_paste}");
    let paste_id = put_paste["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let paste_local_path = put_paste["result"]["path"].as_str().unwrap().to_owned();

    let binary_payload: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF, 0x01, 0x02, 0xFE];
    let session_files = server
        .service::<dim_agent_capabilities::host::SessionFiles>()
        .expect("SessionFiles service");
    let stored_blob = session_files
        .0
        .put(
            session_id.clone(),
            "blob.bin".into(),
            binary_payload.clone(),
            CancellationToken::new(),
        )
        .await
        .expect("store binary session file");

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [
                        {"type": "text", "text": "inspect attachments"},
                        {
                            "type": "attachment",
                            "fileId": paste_id,
                            "name": "paste.txt",
                            "bytes": paste_content.len(),
                            "text": format!("[Pasted text: {paste_local_path} (2 lines)]")
                        },
                        {
                            "type": "attachment",
                            "fileId": stored_blob.file_id,
                            "name": "blob.bin",
                            "bytes": binary_payload.len(),
                            "text": format!("[Attached file: {}]", stored_blob.path.display())
                        }
                    ]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let first_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    let expected_a_stage_root = remote_a_home
        .join(".dim")
        .join("session-files")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        first_request_json.contains("env: worker-a")
            && first_request_json.contains(&paste_id)
            && first_request_json.contains(&stored_blob.file_id)
            && first_request_json.contains(&expected_a_stage_root),
        "projected request must stage attachments onto worker-a: {first_request_json}"
    );
    assert!(
        !first_request_json.contains(&paste_local_path)
            && !first_request_json.contains(stored_blob.path.to_str().unwrap()),
        "remote-only session must never leak App Server local paths: {first_request_json}"
    );

    let staged_paste_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&paste_id)
        .join("paste.txt");
    let staged_blob_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&stored_blob.file_id)
        .join("blob.bin");
    assert_eq!(
        std::fs::read_to_string(&staged_paste_path).unwrap(),
        paste_content
    );
    assert_eq!(std::fs::read(&staged_blob_path).unwrap(), binary_payload);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&staged_blob_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }

    model.push_turn(vec![
        vec![
            ("read", json!({"path": staged_paste_path.to_str().unwrap()})),
            (
                "write",
                json!({
                    "path": staged_paste_path.to_str().unwrap(),
                    "content": "overwrite-staged"
                }),
            ),
        ],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "read staged attachment").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("secret-paste-line-1"),
        "staged session file must be readable without approval: {:?}",
        results[0]
    );
    assert!(
        results[1].1 && results[1].2.contains("session-owned"),
        "staged session file must deny writes as session-owned: {:?}",
        results[1]
    );

    let overflow_payload = b"{\"event\":\"from-hub\"}".to_vec();
    let stored_event = session_files
        .0
        .put(
            session_id.clone(),
            "event.json".into(),
            overflow_payload.clone(),
            CancellationToken::new(),
        )
        .await
        .expect("store overflow event file");
    let event_local_path = stored_event.path.to_str().unwrap().to_owned();
    live_session(&server, &session_id)
        .line("main")
        .unwrap()
        .context()
        .input(dim_agent_types::InputMessageData {
            blocks: vec![dim_agent_types::InputBlock::Raw {
                text: format!(
                    "<dim-event source=\"hub\" type=\"alert\" file=\"{event_local_path}\" bytes=\"{}\"/>",
                    overflow_payload.len()
                ),
                key: None,
                retire: false,
            }],
            user: Some(dim_agent_types::UserInput {
                content: vec![dim_agent_types::ContentBlock::Text {
                    text: "handle hub event".into(),
                }],
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let event_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    let staged_event_path = remote_a_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&stored_event.file_id)
        .join("event.json");
    assert!(
        event_request_json.contains("env=\\\"worker-a\\\"")
            && event_request_json.contains(staged_event_path.to_str().unwrap())
            && !event_request_json.contains(&event_local_path),
        "dim-event overflow file must stage onto worker-a without leaking local path: {event_request_json}"
    );
    assert_eq!(std::fs::read(&staged_event_path).unwrap(), overflow_payload);

    let attach_b = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "makeDefault": true
            }),
        )
        .await;
    assert!(attach_b.get("error").is_none(), "{attach_b}");
    run_turn(&mut client, &session_id, "switched to worker-b").await;

    let switch_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    let staged_b_paste_path = remote_b_home
        .join(".dim")
        .join("session-files")
        .join(&session_id)
        .join(&paste_id)
        .join("paste.txt");
    assert!(
        switch_request_json.contains("env: worker-b")
            && switch_request_json.contains(staged_b_paste_path.to_str().unwrap()),
        "switching defaultEnv to worker-b must stage attachments onto worker-b: {switch_request_json}"
    );
    assert_eq!(
        std::fs::read_to_string(&staged_b_paste_path).unwrap(),
        paste_content
    );

    let detach_a = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detach_a.get("error").is_none(), "{detach_a}");
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_b).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs
        .available_services(&MountTarget::remote("worker-b").unwrap())
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker-b services did not unmount"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let offline_paste = "offline-paste-only\n";
    let put_offline = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": offline_paste}),
        )
        .await;
    assert!(put_offline.get("error").is_none(), "{put_offline}");
    let offline_id = put_offline["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let offline_local_path = put_offline["result"]["path"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": offline_id,
                        "name": "paste.txt",
                        "bytes": offline_paste.len(),
                        "text": format!("[Pasted text: {offline_local_path} (1 lines)]")
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let offline_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&**captured.last().unwrap()).unwrap()
    };
    assert!(
        offline_request_json.contains("unavailable on offline env worker-b")
            && offline_request_json.contains(&offline_id)
            && !offline_request_json.contains(&offline_local_path),
        "offline remote-only session must report unavailability without leaking local path: {offline_request_json}"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_only_session_preserves_legacy_output_and_attachment_format() {
    let home = Home::new();
    let mut huge = String::new();
    for line in 1..=900 {
        huge.push_str(&format!(
            "local-huge-line-{line:04}-0123456789abcdef0123456789abcdef\n"
        ));
    }
    std::fs::write(home.local_dir().join("huge.txt"), &huge).unwrap();

    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("read", json!({"path": "huge.txt"})),
            (
                "exec",
                json!({
                    "command": "sh -c 'i=0; while [ $i -lt 700 ]; do printf \"local-exec-%04d-0123456789abcdef0123456789abcdef\\n\" \"$i\"; i=$((i+1)); done'"
                }),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let paste = "local-paste-text\n";
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste}),
        )
        .await;
    assert!(put.get("error").is_none(), "{put}");
    let paste_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    let paste_path = put["result"]["path"].as_str().unwrap().to_owned();
    let legacy_text = format!("[Pasted text: {paste_path} (1 lines)]");

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": paste_id,
                        "name": "paste.txt",
                        "bytes": paste.len(),
                        "text": legacy_text
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        !results[0].1 && results[0].2.contains("Full output:") && !results[0].2.contains("Env:"),
        "local-only read offload must keep legacy format without Env prefix: {:?}",
        results[0]
    );
    assert!(
        !results[1].1
            && results[1].2.contains("Output saved to:")
            && !results[1].2.contains("Env:"),
        "local-only exec output must keep legacy format without Env prefix: {:?}",
        results[1]
    );

    let first_request_json = {
        let captured = requests.lock().unwrap();
        serde_json::to_string(&*captured[0]).unwrap()
    };
    assert!(
        first_request_json.contains(&legacy_text) && !first_request_json.contains("| env:"),
        "local-only attachment must keep legacy text untouched: {first_request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_exec_large_output_preserves_absent_host_path_and_preview() {
    use dim_agent_capabilities::environment::{RemoteHostInfo, RemoteShellStatus};
    use dim_agent_capabilities::host_platform::{
        ExecShellRuntime, Os, OutputEncoding, OutputPathReply, ShellEdition, ShellSource,
        SpawnReply, SpawnRequest, WaitReply, WaitRequest, WaitStatus,
    };
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use std::collections::HashMap;

    struct UnusedFsHost;
    impl HostDispatch for UnusedFsHost {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct AbsentPathDescribe {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }
    impl HostDispatch for AbsentPathDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Ok(BridgeValue::from(json!({
                "target": self.target,
                "os": "linux",
                "arch": "x86_64",
                "home": self.remote_home,
                "roots": [self.remote_root],
                "services": ["fsHost", "hostPlatform"]
            })))
        }
    }

    struct AbsentPathPlatform {
        remote_home: String,
        remote_root: String,
        tasks: Arc<Mutex<HashMap<String, (String, String)>>>,
    }
    impl HostDispatch for AbsentPathPlatform {
        fn methods(&self) -> Option<Value> {
            Some(json!({
                "info": "async",
                "spawn": "async",
                "wait": "async",
                "kill": "async",
                "settle": "async",
                "tail": "async",
                "retainOutput": "async"
            }))
        }
        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let mut arg_list = match args {
                BridgeValue::List(items) => items.into_iter(),
                other => vec![other].into_iter(),
            };
            match method {
                "info" => {
                    let info = RemoteHostInfo {
                        os: Os::Linux,
                        arch: "x86_64".into(),
                        home: self.remote_home.clone(),
                        timezone: None,
                        exec_root: self.remote_root.clone(),
                        platform_roots: vec![self.remote_root.clone()],
                        exec_shell: RemoteShellStatus::Available(ExecShellRuntime {
                            executable_path: "/bin/sh".into(),
                            edition: ShellEdition::Sh,
                            source: ShellSource::Fallback,
                            output_encoding: OutputEncoding::Utf8,
                        }),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(info).unwrap()))
                }
                "spawn" => {
                    let req: SpawnRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let output_path = format!("{}/{}.log", req.output_dir, req.task_id);
                    self.tasks
                        .lock()
                        .unwrap()
                        .insert(req.task_id.clone(), (req.command, output_path.clone()));
                    let reply = SpawnReply {
                        task_id: req.task_id,
                        output_path: Some(output_path),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "retainOutput" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let output_path = self.tasks.lock().unwrap()[&task_id].1.clone();
                    let reply = OutputPathReply { output_path };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "tail" => Ok(BridgeValue::from(json!({
                    "text": "remote-bg-running-tail",
                    "totalBytes": 42_000,
                    "truncated": false
                }))),
                "wait" => {
                    let req: WaitRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let (command, output_path) = self.tasks.lock().unwrap()[&req.task_id].clone();
                    if command == "accepted-then-dropped" {
                        return Err(BridgeError::binding(
                            "disconnected",
                            "reply lost".to_owned(),
                            None,
                        ));
                    }
                    let (status, exit_code, preview) = match command.as_str() {
                        "fg-ok" => (WaitStatus::Exited, Some(0), "remote-fg-ok-preview"),
                        "fg-fail" => (WaitStatus::Exited, Some(1), "remote-fg-fail-preview"),
                        "fg-timeout" => (WaitStatus::TimedOut, None, "remote-fg-timeout-preview"),
                        "fg-cancel" => (WaitStatus::Cancelled, None, "remote-fg-cancel-preview"),
                        "bg-ok" => (WaitStatus::Exited, Some(0), "remote-bg-ok-preview"),
                        other => panic!("unexpected command {other}"),
                    };
                    let reply = WaitReply {
                        status,
                        text: None,
                        exit_code,
                        signal: None,
                        duration_ms: 25,
                        output_path: Some(output_path),
                        output_bytes: 42_000,
                        output_truncated: false,
                        preview: preview.into(),
                        preview_truncated: true,
                        failure: None,
                        failure_note: None,
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "kill" | "settle" => Ok(BridgeValue::from(Value::Null)),
                other => Err(BridgeError::value(format!("unexpected method {other}"))),
            }
        }
    }

    struct AbsentRemotePlugin {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }
    impl rutis::host::DynPlugin for AbsentRemotePlugin {
        fn name(&self) -> &str {
            "absent-remote-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let remote_home = self.remote_home.clone();
            let remote_root = self.remote_root.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fsHost@{target}")),
                    Arc::new(UnusedFsHost),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(AbsentPathPlatform {
                        remote_home: remote_home.clone(),
                        remote_root: remote_root.clone(),
                        tasks: Arc::new(Mutex::new(HashMap::new())),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(AbsentPathDescribe {
                        target,
                        remote_home,
                        remote_root,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let absent_root = format!("/nonexistent-remote-host-{}", uuid::Uuid::new_v4());
    let remote_home = format!("{absent_root}/home");
    let remote_work = format!("{absent_root}/work");
    assert!(!Path::new(&absent_root).exists());

    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            (
                "exec",
                json!({"command": "fg-ok", "title": "Foreground ok", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-fail", "title": "Foreground fail", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-timeout", "title": "Foreground timeout", "env": "remote-absent"}),
            ),
            (
                "exec",
                json!({"command": "fg-cancel", "title": "Foreground cancel", "env": "remote-absent"}),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model.clone(), false).await;
    let view = server.root().plugin(AbsentRemotePlugin {
        target: "remote-absent",
        remote_home: remote_home.clone(),
        remote_root: remote_work,
    });
    wait_fiber_active(&view).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote("remote-absent").unwrap();
    envs.wait_target(
        &target,
        &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote-absent mounted");

    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", "remote-absent"],
                "permissionPolicy": {
                    "preset": "workspace-write",
                    "allowedTools": ["exec"]
                }
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "run remote foreground execs").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 4, "{results:?}");

    let expected_prefix = format!("{remote_home}/.dim/exec/{session_id}/");
    for (index, (expect_error, expected_note, expected_preview, expect_structured_path)) in [
        (false, None, "remote-fg-ok-preview", true),
        (
            true,
            Some("Command exited with code 1."),
            "remote-fg-fail-preview",
            true,
        ),
        (
            true,
            Some("Command timed out."),
            "remote-fg-timeout-preview",
            true,
        ),
        (
            true,
            Some("Command cancelled."),
            "remote-fg-cancel-preview",
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (_, is_error, content, structured) = &results[index];
        assert_eq!(
            *is_error, expect_error,
            "case {index}: {:?}",
            results[index]
        );
        assert!(
            content.contains("Env: remote-absent")
                && content.contains(&format!("Output saved to: {expected_prefix}"))
                && content.contains("Output bytes: 42000")
                && content.contains("Preview:\n")
                && content.contains(expected_preview),
            "case {index} missing expected fields: {content}"
        );
        if let Some(note) = expected_note {
            assert!(
                content.contains(note),
                "case {index} missing note: {content}"
            );
        }
        if expect_structured_path {
            let fields = structured.as_ref().expect("structuredContent");
            assert_eq!(fields["env"], "remote-absent", "{fields}");
            let output_path = fields["outputPath"].as_str().expect("outputPath");
            assert!(output_path.starts_with(&expected_prefix), "{output_path}");
            assert!(!Path::new(output_path).exists(), "{output_path}");
        }
    }

    model.push_turn(vec![
        vec![(
            "exec",
            json!({
                "command": "bg-ok",
                "title": "Background ok",
                "env": "remote-absent",
                "runInBackground": true
            }),
        )],
        vec![],
    ]);
    run_turn(&mut client, &session_id, "run remote background exec").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let bg_task_id = results
        .last()
        .and_then(|entry| entry.3.as_ref())
        .and_then(|fields| fields["taskId"].as_str())
        .expect("background taskId")
        .to_owned();

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    let bg_ended = loop {
        let current_events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let ended = current_events.iter().find_map(|event| match &event.kind {
            EventKind::ExecEnded(data) if data.task_id == bg_task_id => Some(data.clone()),
            _ => None,
        });
        let wake_seen = {
            let captured = requests.lock().unwrap();
            captured.iter().any(|req| {
                let serialized = serde_json::to_string(&**req).unwrap();
                serialized.contains("<dim-notification") && serialized.contains(&bg_task_id)
            })
        };
        if let Some(ended) = ended
            && wake_seen
        {
            break ended;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for remote background exec completion"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let ToolContent::Text(bg_text) = &bg_ended.result.content else {
        panic!("expected text background result");
    };
    assert!(
        bg_text.contains("Env: remote-absent")
            && bg_text.contains(&format!("Output saved to: {expected_prefix}"))
            && bg_text.contains("Output bytes: 42000")
            && bg_text.contains("Command completed.")
            && bg_text.contains("Preview:\n")
            && bg_text.contains("remote-bg-ok-preview"),
        "background completion missing expected fields: {bg_text}"
    );
    let bg_fields = bg_ended
        .result
        .structured_content
        .as_ref()
        .expect("background structuredContent");
    assert_eq!(bg_fields["env"], "remote-absent", "{bg_fields:?}");
    let bg_output_path = bg_fields["outputPath"]
        .as_str()
        .expect("background outputPath");
    assert!(
        bg_output_path.starts_with(&expected_prefix),
        "{bg_output_path}"
    );
    assert!(!Path::new(bg_output_path).exists(), "{bg_output_path}");

    let wake_request_json = {
        let captured = requests.lock().unwrap();
        captured
            .iter()
            .rev()
            .map(|req| serde_json::to_string(&**req).unwrap())
            .find(|text| text.contains("<dim-notification") && text.contains(&bg_task_id))
            .expect("captured wake request")
    };
    assert!(
        wake_request_json.contains("remote-bg-ok-preview")
            && wake_request_json.contains(bg_output_path),
        "wake notification must carry remote preview and output path: {wake_request_json}"
    );
    assert!(!Path::new(&absent_root).exists());

    model.push_turn(vec![
        vec![(
            "exec",
            json!({"command":"accepted-then-dropped","env":"remote-absent"}),
        )],
        vec![],
    ]);
    let attached = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "target": "remote-absent", "onDemand": true}),
        )
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    run_turn(&mut client, &session_id, "accepted then disconnected").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let (_, failed, text, structured) = results.last().expect("the dropped wait result");
    assert!(*failed, "{text}");
    assert!(
        text.contains("its outcome is unknown") && !text.contains("was not sent"),
        "{text}"
    );
    assert_eq!(
        structured.as_ref().expect("structured content")["code"],
        "env_offline"
    );

    drop(client);
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instruction_settings_follow_the_default_environment_without_fallback() {
    use dim_agent_capabilities::prompt::testing::instruction_reads;
    async fn request(
        client: &mut Client,
        model: &CapturingScriptedModel,
        id: &str,
        text: &str,
    ) -> Arc<ModelRequest> {
        let before = model.requests.lock().unwrap().len();
        model.push_turn(vec![vec![]]);
        run_turn(client, id, text).await;
        let requests = model.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            before + 1,
            "missing or extra request for {id} {text}"
        );
        let request = &requests[before];
        assert_eq!(
            request.metadata.as_ref().unwrap().session_id.as_deref(),
            Some(id)
        );
        request.clone()
    }

    let home = Home::new();
    let project = home.worker_a().join("AGENTS.md");
    let user = home.worker_b().join("AGENTS.md");
    let local = home.local_dir().join("AGENTS.md");
    std::fs::write(&project, "REMOTE_PROJECT_RULE").unwrap();
    std::fs::write(&user, "REMOTE_USER_RULE").unwrap();
    std::fs::write(&local, [0xff]).unwrap();
    let local_user = home.0.join("user/AGENTS.md");
    std::fs::create_dir_all(local_user.parent().unwrap()).unwrap();
    std::fs::write(&local_user, "LOCAL_USER_RULE").unwrap();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "remote",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let mut create = json!({"cwd":home.local_dir(),
        "envs":["local",{"target":"remote","cwd":home.worker_a()}],
        "defaultEnv":"remote","projectInstructions":"off"});
    let session = client.rpc("session.create", create.clone()).await;
    let id = session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{session}"));
    let mut previous = request(&mut client, &model, id, "remote user").await;
    let first = serde_json::to_string(&previous.messages).unwrap();
    assert!(first.contains("REMOTE_USER_RULE") && !first.contains("REMOTE_PROJECT_RULE"));
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (0, 1)
    );
    for (target, expected, absent) in [
        ("local", "LOCAL_USER_RULE", "REMOTE_USER_RULE"),
        ("remote", "REMOTE_USER_RULE", "LOCAL_USER_RULE"),
    ] {
        let switched = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":target}),
            )
            .await;
        assert_eq!(switched["result"]["defaultEnv"], target, "{switched}");
        let current = request(&mut client, &model, id, &format!("switched to {target}")).await;
        let delta = serde_json::to_string(&current.messages[previous.messages.len()..]).unwrap();
        assert!(
            delta.contains(expected) && !delta.contains(absent),
            "{delta}"
        );
        assert!(!delta.contains("REMOTE_PROJECT_RULE"));
        previous = current;
    }
    assert_eq!(
        (instruction_reads(&local), instruction_reads(&project)),
        (0, 0)
    );
    let before = instruction_reads(&user);
    create["projectInstructions"] = json!("auto");
    create["userInstructions"] = json!("off");
    let second = client.rpc("session.create", create).await;
    let second_id = second["result"]["sessionId"].as_str().unwrap();
    let project_request = request(&mut client, &model, second_id, "remote project").await;
    let body = serde_json::to_string(&project_request.messages).unwrap();
    assert!(body.contains("REMOTE_PROJECT_RULE") && !body.contains("REMOTE_USER_RULE"));
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (1, before)
    );
    for field in ["projectInstructions", "userInstructions"] {
        let before = instruction_reads(&user);
        let alias = client
            .rpc(
                "session.create",
                json!({
                    "envs":[{"target":"remote","cwd":home.worker_b()}],
                    "defaultEnv":"remote",field:"off"
                }),
            )
            .await;
        assert!(alias.get("error").is_none(), "{alias}");
        let alias_id = alias["result"]["sessionId"].as_str().unwrap();
        let shared = request(&mut client, &model, alias_id, "shared path").await;
        assert!(
            serde_json::to_string(&shared.messages)
                .unwrap()
                .contains("REMOTE_USER_RULE"),
            "{field} off left the enabled source unread"
        );
        assert_eq!(instruction_reads(&user), before + 1, "{field}");
    }
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
}

const ON_DEMAND_NOT_SENT_TEXT: &str = "Environment `worker-a` is not connected right now, which is its normal on-demand state, not a failure. The call was not sent and will not be replayed. Do not ask the user to reconnect it and do not fall back to another environment; start it per the host's instructions, then call the tool again.";

const ON_DEMAND_UNKNOWN_TEXT: &str = "Environment `worker-a` is not connected now. If this call was already sent, its outcome is unknown; check the result before deciding to repeat it. Do not ask the user to reconnect, do not fall back to another environment, and start it per the host's instructions.";
const UNMARKED_OFFLINE_TEXT: &str = "Environment `worker-a` is currently offline. Do not fall back to another environment; ask the user to reconnect or switch environments.";
const UNMARKED_OFFLINE_TEXT_WORKER_B: &str = "Environment `worker-b` is currently offline. Do not fall back to another environment; ask the user to reconnect or switch environments.";

fn stored_session_config(path: &Path, session_id: &str) -> Value {
    let connection = rusqlite::Connection::open(path).expect("session store opens");
    let stored: String = connection
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .expect("session config is stored");
    serde_json::from_str(&stored).expect("stored session config is JSON")
}

fn prompt_json(request: &ModelRequest) -> String {
    serde_json::to_string(request).expect("model request serializes")
}

fn assert_prompt(request: &ModelRequest, expected: &str) {
    let request_json = prompt_json(request);
    assert!(
        request_json.contains(expected),
        "prompt is missing {expected}: {request_json}"
    );
}

#[test]
fn the_environment_list_rejects_a_nested_mark() {
    let parsed = serde_json::from_str::<dim_agent_runtime::SessionEnvironmentsConfig>(
        r#"{"envs":{"box":{"cwd":"/home/box"}},"defaultEnv":"box","onDemandEnvs":["box"]}"#,
    );
    assert!(
        parsed.is_err(),
        "the stored environment list must not accept a second shape for the mark"
    );
}

async fn wait_environment_offline(server: &RunningServer, name: &str) {
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let target = MountTarget::remote(name).expect("valid target");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !envs.available_services(&target).is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "environment `{name}` did not finish disconnecting"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_target_never_connected_reports_not_started_without_approval_or_dispatch() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "touch never-dispatched.txt"}))],
        vec![],
    ]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(env_state["result"]["envs"][0]["target"], "worker-a");
    assert_eq!(
        env_state["result"]["envs"][0]["onDemand"], true,
        "{env_state}"
    );
    assert_eq!(
        env_state["result"]["envs"][0]["online"], false,
        "{env_state}"
    );

    run_turn(&mut client, &session_id, "start the sandbox first").await;

    assert!(
        !client
            .notices
            .iter()
            .any(|msg| msg["method"] == "approval.request"),
        "a rejected on-demand call must not ask for approval: {:?}",
        client.notices
    );
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].1, "{:?}", results[0]);
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert!(
        results[0]
            .3
            .as_ref()
            .is_some_and(|structured| structured["code"] == "env_offline"),
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("never-dispatched.txt").exists(),
        "a rejected on-demand call must not be dispatched"
    );
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"not_started\\\"");
    assert_prompt(
        &request,
        "If a target environment's status is `offline`, report it to the user",
    );
    assert_prompt(&request, "Environment `worker-a` starts on demand");
    assert!(
        !prompt_json(&request).contains("status=\\\"offline\\\""),
        "a marked target must never be shown as offline"
    );

    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let online = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(online["result"]["envs"][0]["online"], true, "{online}");
    assert_eq!(online["result"]["envs"][0]["onDemand"], true, "{online}");
    let after_mount = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    assert_eq!(
        tool_results(&after_mount).len(),
        results.len(),
        "a rejected on-demand call must not be replayed once the target connects"
    );

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmarked_target_keeps_the_offline_wording_unchanged() {
    let home = Home::new();
    let (model, requests) =
        CapturingScriptedModel::new(vec![vec![("exec", json!({"command": "echo hi"}))], vec![]]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{"target": "worker-a", "cwd": home.worker_a()}],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let env_state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        env_state["result"]["envs"][0]["onDemand"], false,
        "{env_state}"
    );

    run_turn(&mut client, &session_id, "run without the sandbox").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, UNMARKED_OFFLINE_TEXT, "{:?}", results[0]);
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"offline\\\"");
    assert_prompt(
        &request,
        "If a target environment is offline, report it to the user instead of falling back to another environment.",
    );
    let request_json = prompt_json(&request);
    assert!(
        !request_json.contains("not_started") && !request_json.contains("starts on demand"),
        "an unmarked target must keep today's prompt: {request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_on_demand_and_unmarked_targets_each_keep_their_own_rule() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![
        vec![
            ("exec", json!({"command": "echo marked"})),
            (
                "exec",
                json!({"command": "echo unmarked", "env": "worker-b"}),
            ),
        ],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true},
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    run_turn(&mut client, &session_id, "one marked and one plain").await;

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[1].2, UNMARKED_OFFLINE_TEXT_WORKER_B,
        "{:?}",
        results[1]
    );
    let request = requests.lock().unwrap()[0].clone();
    assert_prompt(
        &request,
        "<environment id=\\\"worker-a\\\" status=\\\"not_started\\\"",
    );
    assert_prompt(
        &request,
        "<environment id=\\\"worker-b\\\" status=\\\"offline\\\"",
    );
    assert_prompt(
        &request,
        "If a target environment's status is `offline`, report it to the user",
    );
    assert_prompt(&request, "Environment `worker-a` starts on demand");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_mark_survives_restart_and_fork() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "echo before restart"}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }]
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let online = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(online["result"]["envs"][0]["online"], true, "{online}");
    assert_eq!(online["result"]["envs"][0]["onDemand"], true, "{online}");

    tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task_a)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");

    let disconnected = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        disconnected["result"]["envs"][0]["online"], false,
        "{disconnected}"
    );
    assert_eq!(
        disconnected["result"]["envs"][0]["onDemand"], true,
        "{disconnected}"
    );

    run_turn(&mut client, &session_id, "still not connected").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": session_id, "branchId": "main", "limit": 100}),
        )
        .await;
    let cut_at = history["result"]["events"]
        .as_array()
        .expect("history events")
        .iter()
        .rev()
        .find(|event| event["type"] == "turn" && event["name"] == "end")
        .expect("turn end")["sequence"]
        .as_u64()
        .expect("sequence is a number");
    let forked = client
        .rpc(
            "session.fork",
            json!({"sessionId": session_id, "at": cut_at}),
        )
        .await;
    let forked_id = forked["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{forked}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": forked_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let forked_envs = client
        .rpc("session.env.get", json!({"sessionId": forked_id}))
        .await;
    assert_eq!(
        forked_envs["result"]["envs"][0]["onDemand"], true,
        "{forked_envs}"
    );

    let store_path = home.0.join("native").join("dimcode.sqlite");
    let stored = stored_session_config(&store_path, &session_id);
    assert_eq!(stored["onDemandEnvs"], json!(["worker-a"]));
    assert!(
        stored["environments"]
            .as_object()
            .is_some_and(|environments| !environments.contains_key("onDemandEnvs")),
        "the stored environments block must stay readable by older versions: {stored}"
    );
    assert_eq!(
        stored["environments"]["envs"]["worker-a"]["cwd"],
        json!(home.worker_a())
    );

    server.shutdown();
    server.join().await.unwrap();

    let (restarted_model, restarted_requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "echo after restart"}))],
        vec![],
    ]);
    let server = launch_server(&home, restarted_model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let restarted = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        restarted["result"]["envs"][0]["onDemand"], true,
        "{restarted}"
    );
    assert_eq!(
        restarted["result"]["envs"][0]["online"], false,
        "{restarted}"
    );

    run_turn(&mut client, &session_id, "after restart").await;
    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[1].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[1]);
    let request = restarted_requests.lock().unwrap()[0].clone();
    assert_prompt(&request, "status=\\\"not_started\\\"");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_marks_are_rejected_for_local_e2b_and_provisioned_targets() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let local = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "local",
                    "cwd": home.local_dir(),
                    "onDemand": true
                }]
            }),
        )
        .await;
    assert_eq!(
        local["error"]["data"]["appError"], "invalid_params",
        "{local}"
    );

    let provisioned = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "sandbox",
                    "onDemand": true,
                    "provision": "e2b"
                }]
            }),
        )
        .await;
    assert_eq!(
        provisioned["error"]["data"]["appError"], "invalid_params",
        "{provisioned}"
    );

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", {"target": "worker-a", "cwd": home.worker_a()}],
                "defaultEnv": "local"
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let local_attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "target": "local", "onDemand": true}),
        )
        .await;
    assert_eq!(
        local_attach["error"]["data"]["appError"], "invalid_params",
        "{local_attach}"
    );
    let provisioned_attach = client
        .rpc(
            "session.env.attach",
            json!({"sessionId": session_id, "onDemand": true, "provision": "e2b"}),
        )
        .await;
    assert_eq!(
        provisioned_attach["error"]["data"]["appError"], "invalid_params",
        "{provisioned_attach}"
    );

    let marked = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked.get("error").is_none(), "{marked}");
    let envs = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert!(
        envs["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["target"] == "worker-a" && entry["onDemand"] == true),
        "{envs}"
    );
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let stored = stored_session_config(&store_path, &session_id);
    assert_eq!(stored["onDemandEnvs"], json!(["worker-a"]), "{stored}");
    assert!(
        stored["environments"]
            .as_object()
            .is_some_and(|environments| !environments.contains_key("onDemandEnvs")),
        "a stored environment change must keep the single environments shape: {stored}"
    );

    let takeover = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "provision": "e2b"
            }),
        )
        .await;
    assert_eq!(
        takeover["error"]["data"]["appError"], "invalid_params",
        "{takeover}"
    );

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let stored = stored_session_config(&store_path, &session_id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "detaching a target must drop its mark: {stored}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_disconnect_never_dispatches_an_on_demand_call() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("exec", json!({"command": "touch approval-marker.txt"}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");
    let request_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": request_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert!(
        !home.worker_a().join("approval-marker.txt").exists(),
        "a call disconnected while its approval was pending must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

async fn drop_during_exec_wait(
    server: &RunningServer,
    client: &mut Client,
    home: &Home,
    on_demand: bool,
    marker: &str,
    view: FiberView,
    task: tokio::task::JoinHandle<()>,
) -> (String, Option<Value>, bool) {
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": on_demand
                }],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "drop while waiting"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");

    let path = home.worker_a().join(marker);
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the command never reached the environment"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(server, "worker-a").await;
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    let (_, is_error, text, structured) = results.into_iter().next().unwrap();
    (text, structured, is_error)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_exec_wait_keeps_the_base_failure_text_for_every_target() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch marked-drop.txt && sleep 300"}),
        )],
        vec![],
        vec![(
            "exec",
            json!({"command": "touch plain-drop.txt && sleep 300"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let marked = drop_during_exec_wait(
        &server,
        &mut client,
        &home,
        true,
        "marked-drop.txt",
        view,
        task,
    )
    .await;

    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let plain = drop_during_exec_wait(
        &server,
        &mut client,
        &home,
        false,
        "plain-drop.txt",
        view,
        task,
    )
    .await;

    for (on_demand, (text, structured, is_error)) in [(true, marked), (false, plain)] {
        assert!(is_error, "{text}");
        let code = structured
            .as_ref()
            .and_then(|value| value["code"].as_str())
            .unwrap_or_default();
        match (on_demand, code) {
            (true, "env_offline") => assert_eq!(text, ON_DEMAND_UNKNOWN_TEXT, "{text}"),
            (true, "exec_wait_failed") => assert!(
                text.starts_with(
                    "exec wait failed: remote call hostPlatform@worker-a.wait failed:"
                ),
                "{text}"
            ),
            (false, "env_offline") => assert_eq!(text, UNMARKED_OFFLINE_TEXT, "{text}"),
            (false, "exec_wait_failed") => assert!(
                text.starts_with(
                    "exec wait failed: remote call hostPlatform@worker-a.wait failed:"
                ),
                "{text}"
            ),
            _ => panic!("unexpected disconnection result: {on_demand} {code:?} {text}"),
        }
        assert!(
            !text.contains("was not sent") && !text.contains("not executed"),
            "a call that may have been sent must not be reported as not sent: {text}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachments_on_a_marked_target_do_not_call_it_offline() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![]]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}]
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");

    let paste = "on-demand-paste\n";
    let put = client
        .rpc(
            "attachment.put",
            json!({"sessionId": session_id, "text": paste}),
        )
        .await;
    assert!(put.get("error").is_none(), "{put}");
    let attachment_id = put["result"]["attachmentId"].as_str().unwrap().to_owned();
    let local_path = put["result"]["path"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": attachment_id.clone(),
                        "name": "paste.txt",
                        "bytes": paste.len(),
                        "text": format!("[Pasted text: {local_path} (1 lines)]")
                    }]
                }
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let request_json = prompt_json(requests.lock().unwrap().last().expect("model request"));
    assert!(
        request_json.contains("unavailable until the on-demand env worker-a starts"),
        "{request_json}"
    );
    assert!(
        !request_json.contains("unavailable on offline env worker-a"),
        "{request_json}"
    );
    assert!(!request_json.contains(&local_path), "{request_json}");
    assert!(
        request_json.contains("status=\\\"not_started\\\""),
        "{request_json}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_approval_dropped_on_a_marked_target_keeps_the_not_sent_text() {
    let home = Home::new();
    let outside_dir = home.0.join("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside = outside_dir.join("secret.txt");
    std::fs::write(&outside, "TOP_SECRET").unwrap();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![("read", json!({"path": outside.to_str().unwrap()}))],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view_a, task_a) = mount_remote_with_roots(&server, "worker-a", vec![home.0.clone()]).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": [{
                    "target": "worker-a",
                    "cwd": home.worker_a(),
                    "onDemand": true
                }],
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "read outside"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "read");
    assert_eq!(
        approval["params"]["call"]["input"]["env"], "worker-a",
        "{approval}"
    );
    let request_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

    let _ = tokio::time::timeout(WAIT_TIMEOUT, view_a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task_a).await;
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": request_id,
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].1, "{:?}", results[0]);
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_without_envs_clears_inherited_default_environments() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let mut defaults = dim_agent_runtime::SessionConfig {
        tools: None,
        ..Default::default()
    };
    defaults.environments = Some(
        serde_json::from_value(json!({
            "envs": {
                "local": {"cwd": home.local_dir().to_string_lossy()}
            },
            "defaultEnv": "local"
        }))
        .expect("default environments parse"),
    );
    defaults.on_demand_envs = ["local".to_owned()].into();
    let server = launch_server_with_defaults(&home, model, false, defaults).await;
    let mut client = Client::connect(&server).await;

    let created = client
        .rpc("session.create", json!({"cwd": home.worker_b()}))
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let envs = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(
        envs["result"]["envs"].as_array().unwrap().len(),
        1,
        "{envs}"
    );
    assert_eq!(envs["result"]["envs"][0]["target"], "local", "{envs}");
    assert_eq!(
        envs["result"]["envs"][0]["cwd"],
        json!(home.worker_b().to_string_lossy()),
        "a create without envs must not inherit the server default environments: {envs}"
    );
    assert_eq!(
        envs["result"]["envs"][0]["onDemand"], false,
        "a create without envs must not inherit marks: {envs}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_store_writes_keep_listed_marks_and_drop_removed_ones() {
    use rutis_bridge::session::call_service;
    let home = Home::new();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[
                {"target":"worker-a","cwd":home.worker_a(),"onDemand":true},
                {"target":"worker-b","cwd":home.worker_b()}
            ]}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let listed = json!({
        "envs": {
            "worker-a": {"cwd": home.worker_a()},
            "worker-b": {"cwd": home.worker_b()}
        },
        "defaultEnv": "worker-a"
    });
    let reduced = json!({
        "envs": {"worker-b": {"cwd": home.worker_b()}},
        "defaultEnv": "worker-b"
    });

    let kept = call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &listed),
    )
    .await;
    assert!(kept.is_ok(), "{kept:?}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-a"])
    );

    let dropped = call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &reduced),
    )
    .await;
    assert!(dropped.is_ok(), "{dropped:?}");
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");

    let explicit = call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &listed, vec!["worker-b".to_owned()]),
    )
    .await;
    assert!(explicit.is_ok(), "{explicit:?}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-b"])
    );

    let cleared = call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(),),
    )
    .await;
    assert!(cleared.is_ok(), "{cleared:?}");
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("environments").is_none(), "{stored}");
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");

    call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &reduced, vec!["worker-a".to_owned()]),
    )
    .await
    .unwrap();
    call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &listed),
    )
    .await
    .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "a mark for a target that was not listed before must not come back: {stored}"
    );

    call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (
            id.as_str(),
            Option::<Value>::None,
            vec!["worker-a".to_owned()],
        ),
    )
    .await
    .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(stored.get("environments").is_none(), "{stored}");
    assert!(stored.get("onDemandEnvs").is_none(), "{stored}");
    call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &listed),
    )
    .await
    .unwrap();
    let stored = stored_session_config(&store_path, &id);
    assert!(
        stored.get("onDemandEnvs").is_none(),
        "a mark without an environment list must not come back: {stored}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_writes_of_an_unusable_mark_never_take_effect() {
    use dim_agent_runtime::TimelineStore;
    use rutis_bridge::session::call_service;
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![], vec![]]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    run_turn(&mut client, &id, "fork point").await;
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": id, "branchId": "main", "limit": 100}),
        )
        .await;
    let at = history["result"]["events"]
        .as_array()
        .expect("history events")
        .iter()
        .rev()
        .find(|event| event["type"] == "turn" && event["name"] == "end")
        .expect("turn end")["sequence"]
        .as_u64()
        .expect("sequence is a number");

    let store = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    let mut config: Value =
        serde_json::from_str(&store.session_config_text(&id).await.unwrap().unwrap()).unwrap();
    config["onDemandEnvs"] = json!(["local"]);
    let dest = uuid::Uuid::new_v4().to_string();
    call_service::<()>(
        server.root(),
        "store",
        "forkSession",
        (id.as_str(), &dest, at, config.to_string()),
    )
    .await
    .unwrap();
    let timeline = store.timeline_store();
    let forked = timeline
        .session_config(&dest)
        .await
        .unwrap()
        .expect("the fork is stored");
    assert!(
        dim_agent_capabilities::environment::SessionEnvironments::from_config(&forked)
            .get()
            .on_demand_envs
            .is_empty(),
        "a local mark must never count"
    );
    let parsed: dim_agent_runtime::SessionConfig = serde_json::from_value(config.clone()).unwrap();
    timeline
        .create_session("direct-mark-write", &parsed)
        .await
        .unwrap();
    let saved = timeline
        .session_config("direct-mark-write")
        .await
        .unwrap()
        .expect("the direct write is stored");
    assert!(
        dim_agent_capabilities::environment::SessionEnvironments::from_config(&saved)
            .get()
            .on_demand_envs
            .is_empty(),
        "a local mark must never count"
    );
    drop(store);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let store_path = home.0.join("native").join("dimcode.sqlite");
    {
        let connection = rusqlite::Connection::open(&store_path).expect("session store opens");
        connection
            .execute(
                "UPDATE agent_sessions SET config=?2 WHERE session_id=?1",
                rusqlite::params![&id, config.to_string()],
            )
            .expect("the stored mark is written");
    }
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": id}))
        .await;
    let local = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "local")
        .expect("the local environment");
    assert_eq!(local["onDemand"], false, "{state}");
    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": id, "target": "worker-a"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");

    run_turn(&mut client, &id, "after the local mark was written").await;
    let request = requests.lock().unwrap().last().cloned().unwrap();
    let contents = prompt_json(&request);
    assert!(
        !contents.contains("Environment `local` starts on demand"),
        "{contents}"
    );
    assert!(
        !contents.contains("id=\\\"local\\\" status=\\\"not_started\\\""),
        "{contents}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_marks_survive_e2b_ownership_changes() {
    let home = Home::new();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    super::e2b_environment_flow::prepare_mock_e2b(&server, home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let entry = |envs: &Value, target: &str| -> (bool, bool) {
        let env = envs
            .as_array()
            .expect("environments")
            .iter()
            .find(|entry| entry["target"] == target)
            .unwrap_or_else(|| panic!("{target} is missing: {envs}"));
        (
            env["online"].as_bool().expect("online"),
            env["onDemand"].as_bool().expect("onDemand"),
        )
    };

    let recycled = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": ["local", {"target": "recycled", "provision": "e2b"}]
            }),
        )
        .await;
    let recycled = recycled["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{recycled}"))
        .to_owned();
    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": recycled, "target": "recycled"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let reattached = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": recycled,
                "target": "recycled",
                "cwd": home.worker_b(),
                "makeDefault": true,
                "onDemand": true
            }),
        )
        .await;
    assert!(reattached.get("error").is_none(), "{reattached}");
    assert_eq!(
        entry(&reattached["result"]["envs"], "recycled"),
        (false, true),
        "{reattached}"
    );
    model.push_turn(vec![
        vec![("exec", json!({"command": "echo recycled"}))],
        vec![],
    ]);
    run_turn(
        &mut client,
        &recycled,
        "the recycled name on a plain target",
    )
    .await;
    let request = requests.lock().unwrap().last().cloned().unwrap();
    assert_prompt(&request, "status=\\\"not_started\\\"");
    assert!(
        prompt_json(&request).contains("starts on demand"),
        "the new mark must reach the model"
    );
    let events = chain_events(&live_session(&server, &recycled), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    let (_, failed, text, structured) = results.last().unwrap();
    assert!(*failed, "{text}");
    assert!(
        text.contains("`recycled` is not connected right now")
            && text.contains("The call was not sent and will not be replayed"),
        "{text}"
    );
    assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");

    let mut ids = Vec::new();
    for standalone in [true, false] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": [
                        "local",
                        {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                    ],
                    "defaultEnv": "worker-a",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let id = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        ids.push(id.clone());
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
        let mut connect = json!({"name": "worker-a"});
        if !standalone {
            connect["ownerSession"] = json!(id);
        }
        let connected = client.rpc("environments.e2b.connect", connect).await;
        assert!(connected.get("error").is_none(), "{connected}");
        let connected_state = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&connected_state["result"]["envs"], "worker-a"),
            (true, true),
            "{connected_state}"
        );
        if standalone {
            let owned = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": id,
                        "target": "worker-a",
                        "owner": true,
                        "makeDefault": true
                    }),
                )
                .await;
            assert!(owned.get("error").is_none(), "{owned}");
            assert_eq!(
                entry(&owned["result"]["envs"], "worker-a"),
                (true, true),
                "{owned}"
            );
            let notice = client
                .next_notice(|msg| {
                    msg["method"] == "session.notice"
                        && msg["params"]["data"]["version"] == owned["result"]["version"]
                        && msg["params"]["data"].get("outcome").is_some()
                })
                .await;
            assert_eq!(
                entry(&notice["params"]["data"]["envs"], "worker-a"),
                (true, true),
                "{notice}"
            );
            let owned_state = client
                .rpc("session.env.get", json!({"sessionId": id}))
                .await;
            assert_eq!(
                entry(&owned_state["result"]["envs"], "worker-a"),
                (true, true),
                "{owned_state}"
            );
        }
        let disconnected = client
            .rpc("environments.e2b.disconnect", json!({"name": "worker-a"}))
            .await;
        assert!(disconnected.get("error").is_none(), "{disconnected}");
        let idle = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&idle["result"]["envs"], "worker-a"),
            (false, true),
            "{idle}"
        );

        model.push_turn(vec![
            vec![("exec", json!({"command": "echo after disconnect"}))],
            vec![],
        ]);
        run_turn(&mut client, &id, "after the sandbox released the name").await;
        let request = requests.lock().unwrap().last().cloned().unwrap();
        assert_prompt(&request, "status=\\\"not_started\\\"");
        assert!(
            prompt_json(&request).contains("starts on demand"),
            "the mark must keep its rule after the sandbox is gone"
        );
        let events = chain_events(&live_session(&server, &id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().unwrap();
        assert!(*failed, "{text}");
        assert_eq!(text, ON_DEMAND_NOT_SENT_TEXT);
        assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");

        let history = client
            .rpc(
                "session.history",
                json!({"sessionId": id, "branchId": "main", "limit": 100}),
            )
            .await;
        let at = history["result"]["events"]
            .as_array()
            .expect("history events")
            .iter()
            .rev()
            .find(|event| event["type"] == "turn" && event["name"] == "end")
            .expect("turn end")["sequence"]
            .clone();
        let fork = client
            .rpc("session.fork", json!({"sessionId": id, "at": at}))
            .await;
        let fork = fork["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{fork}"))
            .to_owned();
        let attached = client
            .rpc("session.attach", json!({"sessionId": fork}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
        let forked = client
            .rpc("session.env.get", json!({"sessionId": fork}))
            .await;
        assert_eq!(
            entry(&forked["result"]["envs"], "worker-a"),
            (false, true),
            "{forked}"
        );

        if standalone {
            let detached = client
                .rpc(
                    "session.env.detach",
                    json!({"sessionId": id, "target": "worker-a"}),
                )
                .await;
            assert!(detached.get("error").is_none(), "{detached}");
            let reused = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": id,
                        "target": "worker-a",
                        "cwd": home.worker_b(),
                        "makeDefault": true,
                        "onDemand": true
                    }),
                )
                .await;
            assert!(reused.get("error").is_none(), "{reused}");
            assert_eq!(
                entry(&reused["result"]["envs"], "worker-a"),
                (false, true),
                "{reused}"
            );
            let switched = client
                .rpc(
                    "session.env.set_default",
                    json!({"sessionId": id, "target": "worker-a"}),
                )
                .await;
            assert!(switched.get("error").is_none(), "{switched}");
            assert_eq!(
                entry(&switched["result"]["envs"], "worker-a"),
                (false, true),
                "{switched}"
            );
        }
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    for id in ids {
        let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
        assert!(attached.get("error").is_none(), "{attached}");
        let state = client
            .rpc("session.env.get", json!({"sessionId": id}))
            .await;
        assert_eq!(
            entry(&state["result"]["envs"], "worker-a"),
            (false, true),
            "{state}"
        );
        model.push_turn(vec![
            vec![("exec", json!({"command": "echo after restart"}))],
            vec![],
        ]);
        run_turn(&mut client, &id, "after restart").await;
        let request = requests.lock().unwrap().last().cloned().unwrap();
        assert_prompt(&request, "status=\\\"not_started\\\"");
        assert!(
            prompt_json(&request).contains("starts on demand"),
            "the mark must survive a restart"
        );
        let events = chain_events(&live_session(&server, &id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().unwrap();
        assert!(*failed, "{text}");
        assert_eq!(text, ON_DEMAND_NOT_SENT_TEXT);
        assert_eq!(structured.as_ref().unwrap()["code"], "env_offline");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_mark_added_through_attach_changes_the_disconnect_text() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch added-while-approving.txt"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");

    let marked = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked.get("error").is_none(), "{marked}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    let worker = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a");
    assert_eq!(worker["onDemand"], true, "{state}");

    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, ON_DEMAND_NOT_SENT_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[0].3.as_ref().unwrap()["code"],
        "env_offline",
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("added-while-approving.txt").exists(),
        "the call must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_time_mark_cleared_through_detach_changes_the_disconnect_text() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![
        vec![(
            "exec",
            json!({"command": "touch cleared-while-approving.txt"}),
        )],
        vec![],
    ]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true}
                ],
                "defaultEnv": "worker-a",
                "permissionPolicy": {"preset": "workspace-write"}
            }),
        )
        .await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(attached.get("error").is_none(), "{attached}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session_id, "branchId": "main", "text": "ask first"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let approval = client
        .next_notice(|msg| msg["method"] == "approval.request")
        .await;
    assert_eq!(approval["params"]["call"]["name"], "exec");

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": session_id, "target": "worker-a"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let reintroduced = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-a",
                "cwd": home.worker_a(),
                "makeDefault": true
            }),
        )
        .await;
    assert!(reintroduced.get("error").is_none(), "{reintroduced}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": session_id}))
        .await;
    let worker = state["result"]["envs"]
        .as_array()
        .expect("environments")
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a");
    assert_eq!(worker["onDemand"], false, "{state}");

    tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
        .await
        .expect("the remote view closes before the timeout")
        .expect("the remote view disposes");
    tokio::time::timeout(WAIT_TIMEOUT, task)
        .await
        .expect("the remote endpoint ends before the timeout")
        .expect("the remote endpoint closes cleanly");
    wait_environment_offline(&server, "worker-a").await;
    let responded = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "requestId": approval["params"]["requestId"],
                "decision": "allow"
            }),
        )
        .await;
    assert!(responded.get("error").is_none(), "{responded}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let events = chain_events(&live_session(&server, &session_id), "main", ..)
        .await
        .unwrap();
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].2, UNMARKED_OFFLINE_TEXT, "{:?}", results[0]);
    assert_eq!(
        results[0].3.as_ref().unwrap()["code"],
        "env_offline",
        "{:?}",
        results[0]
    );
    assert!(
        !home.worker_a().join("cleared-while-approving.txt").exists(),
        "the call must not be dispatched"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_cleared_mark_survives_default_switch_detach_and_attach() {
    use rutis_bridge::session::call_service;
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model.clone(), false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a(), "onDemand": true},
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let store_path = home.0.join("native").join("dimcode.sqlite");
    let environments = stored_session_config(&store_path, &id)["environments"].clone();
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-a"])
    );
    call_service::<()>(
        server.root(),
        "store",
        "setSessionEnvironments",
        (id.as_str(), &environments, Vec::<String>::new()),
    )
    .await
    .unwrap();
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none()
    );

    let switched = client
        .rpc(
            "session.env.set_default",
            json!({"sessionId": id, "target": "local"}),
        )
        .await;
    assert!(switched.get("error").is_none(), "{switched}");
    assert_eq!(switched["result"]["defaultEnv"], "local", "{switched}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "a default switch must keep the stored marks of names listed before and after"
    );

    let detached = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": id, "target": "worker-b"}),
        )
        .await;
    assert!(detached.get("error").is_none(), "{detached}");
    let introduced = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": id,
                "target": "worker-c",
                "cwd": home.worker_b()
            }),
        )
        .await;
    assert!(introduced.get("error").is_none(), "{introduced}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "detach and attach must not write other targets' marks back"
    );
    let marked_again = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": id,
                "target": "worker-b",
                "cwd": home.worker_b(),
                "onDemand": true
            }),
        )
        .await;
    assert!(marked_again.get("error").is_none(), "{marked_again}");
    assert_eq!(
        stored_session_config(&store_path, &id)["onDemandEnvs"],
        json!(["worker-b"]),
        "a marked attach must set only its own target"
    );
    let detached_again = client
        .rpc(
            "session.env.detach",
            json!({"sessionId": id, "target": "worker-b"}),
        )
        .await;
    assert!(detached_again.get("error").is_none(), "{detached_again}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none(),
        "detach must drop only the removed target's mark"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let attached = client.rpc("session.attach", json!({"sessionId": id})).await;
    assert!(attached.get("error").is_none(), "{attached}");
    let state = client
        .rpc("session.env.get", json!({"sessionId": id}))
        .await;
    let envs = state["result"]["envs"].as_array().expect("environments");
    assert_eq!(state["result"]["defaultEnv"], "local", "{state}");
    let worker = envs
        .iter()
        .find(|entry| entry["target"] == "worker-a")
        .expect("worker-a stays listed");
    assert_eq!(worker["onDemand"], false, "{state}");
    let marked: Vec<_> = envs
        .iter()
        .filter(|entry| entry["onDemand"] == true)
        .map(|entry| entry["target"].clone())
        .collect();
    assert!(marked.is_empty(), "{state}");
    assert!(
        stored_session_config(&store_path, &id)
            .get("onDemandEnvs")
            .is_none()
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_writer_does_not_fail_environment_writes() {
    let home = Home::new();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let mut client = Client::connect(&server).await;
    let plain = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-a", "cwd": home.worker_a()}
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let plain = plain["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{plain}"))
        .to_owned();
    let marked = client
        .rpc(
            "session.create",
            json!({
                "cwd": home.local_dir(),
                "envs": [
                    "local",
                    {"target": "worker-b", "cwd": home.worker_b()}
                ],
                "defaultEnv": "worker-b"
            }),
        )
        .await;
    let marked = marked["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{marked}"))
        .to_owned();
    for session in [&plain, &marked] {
        let attached = client
            .rpc("session.attach", json!({"sessionId": session}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
    }

    let store_path = home.0.join("native").join("dimcode.sqlite");
    let holder = rusqlite::Connection::open(&store_path).expect("the raw store opens");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the other connection holds the write lock");

    let mut plain_client = Client::connect(&server).await;
    let plain_id = plain.clone();
    let default_switch = tokio::spawn(async move {
        plain_client
            .rpc(
                "session.env.set_default",
                json!({"sessionId": plain_id, "target": "local"}),
            )
            .await
    });
    let mut marked_client = Client::connect(&server).await;
    let marked_id = marked.clone();
    let attach_cwd = home.worker_a();
    let mark_attach = tokio::spawn(async move {
        marked_client
            .rpc(
                "session.env.attach",
                json!({
                    "sessionId": marked_id,
                    "target": "worker-c",
                    "cwd": attach_cwd,
                    "onDemand": true
                }),
            )
            .await
    });

    let mut default_switch = default_switch;
    let mut mark_attach = mark_attach;
    let early = tokio::time::timeout(Duration::from_millis(250), async {
        (&mut default_switch).await.unwrap();
        (&mut mark_attach).await.unwrap();
    })
    .await;
    assert!(
        early.is_err(),
        "a request must wait for the writer instead of returning while the lock is held"
    );

    holder.execute_batch("COMMIT").expect("the writer releases");
    drop(holder);

    let (switched, attached) = tokio::join!(default_switch, mark_attach);
    let switched = switched.expect("the default-switch request finishes");
    let attached = attached.expect("the mark request finishes");
    assert!(switched.get("error").is_none(), "{switched}");
    assert_eq!(switched["result"]["defaultEnv"], "local", "{switched}");
    let plain_envs = switched["result"]["envs"].as_array().expect("environments");
    assert!(
        plain_envs
            .iter()
            .all(|entry| entry["onDemand"].as_bool() == Some(false)),
        "{switched}"
    );
    assert!(
        plain_envs.iter().any(|entry| entry["target"] == "worker-a"),
        "{switched}"
    );
    assert!(attached.get("error").is_none(), "{attached}");
    let marked_envs = attached["result"]["envs"].as_array().expect("environments");
    let marked_entries: Vec<_> = marked_envs
        .iter()
        .filter(|entry| entry["onDemand"] == true)
        .map(|entry| entry["target"].clone())
        .collect();
    assert_eq!(marked_entries, vec![json!("worker-c")], "{attached}");

    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_read_started_before_a_disable_never_reaches_the_file_service() {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use tokio::sync::Notify;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    struct DummyService {
        reads: Arc<AtomicUsize>,
    }
    impl HostDispatch for DummyService {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }
        fn invoke(&self, method: &str, _args: BridgeValue) -> BridgeReply {
            if method == "read" {
                self.reads.fetch_add(1, SeqCst);
                return Ok(BridgeValue::from(json!({
                    "data": null,
                    "size": 0,
                    "eof": true
                })));
            }
            Err(BridgeError::value("unused"))
        }
    }

    struct RecoverableDescribe {
        target: &'static str,
        home: String,
        slow_once: Arc<AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
    }
    impl HostDispatch for RecoverableDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }
        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            let target = self.target;
            let home = self.home.clone();
            let slow = self.slow_once.swap(false, SeqCst);
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Ok(BridgeValue::cancellable_future(async move {
                if slow {
                    slow_entered.notify_waiters();
                    slow_release.notified().await;
                }
                Ok(BridgeValue::from(json!({
                    "target": target,
                    "os": "linux",
                    "arch": "x86_64",
                    "home": home,
                    "roots": [home],
                    "services": ["fsHost", "hostPlatform"]
                })))
            }))
        }
    }

    struct RecoverableEnvPlugin {
        target: &'static str,
        home: String,
        reads: Arc<AtomicUsize>,
        slow_once: Arc<AtomicBool>,
        slow_entered: Arc<Notify>,
        slow_release: Arc<Notify>,
    }
    impl rutis::host::DynPlugin for RecoverableEnvPlugin {
        fn name(&self) -> &str {
            "recoverable-env"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let home = self.home.clone();
            let reads = self.reads.clone();
            let slow_once = self.slow_once.clone();
            let slow_entered = self.slow_entered.clone();
            let slow_release = self.slow_release.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fsHost@{target}")),
                    Arc::new(DummyService {
                        reads: reads.clone(),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DummyService { reads }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(RecoverableDescribe {
                        target,
                        home,
                        slow_once,
                        slow_entered,
                        slow_release,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let home = Home::new();
    let remote_root = home.0.clone();
    std::fs::write(remote_root.join("AGENTS.md"), "REMOTE_RULE").unwrap();
    let (model, _) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let remote_reads = Arc::new(AtomicUsize::new(0));
    let slow_once = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let plugin = server.root().plugin(RecoverableEnvPlugin {
        target: "reviewremote",
        home: remote_root.display().to_string(),
        reads: remote_reads.clone(),
        slow_once: slow_once.clone(),
        slow_entered: entered.clone(),
        slow_release: release.clone(),
    });
    wait_fiber_active(&plugin).await;
    let target = MountTarget::remote("reviewremote").unwrap();
    server
        .service::<ExecutionEnvironments>()
        .unwrap()
        .wait_target(
            &target,
            &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .unwrap();
    let mut client = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.local_dir(),
                "envs":["local",{"target":"reviewremote","cwd":remote_root}],
                "defaultEnv":"reviewremote","userInstructions":"off"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let path = remote_root.join("AGENTS.md");
    let p = path.as_path();
    let reads = || {
        (
            dim_agent_capabilities::prompt::testing::instruction_reads(p),
            remote_reads.load(SeqCst),
        )
    };
    let before = reads();
    assert!(before.0 > 0 && before.1 > 0, "initial reads={before:?}");
    let wait = entered.notified();
    tokio::pin!(wait);
    wait.as_mut().enable();
    slow_once.store(true, SeqCst);
    let refresh = client.rpc(
        "session.prompt.refresh",
        json!({"sessionId":id,"branchId":"main"}),
    );
    let disable = async {
        tokio::time::timeout(WAIT_TIMEOUT, wait).await.unwrap();
        let changed = other
            .rpc(
                "session.host_config.update",
                json!({
                    "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
                }),
            )
            .await;
        assert!(changed.get("error").is_none(), "{changed}");
        release.notify_one();
    };
    let (result, _) = tokio::join!(refresh, disable);
    assert!(result.get("error").is_none(), "refresh={result}");
    let after = reads();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(before, after, "refresh={result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_disconnect_before_only_project_off() {
    use dim_agent_capabilities::{
        prompt_sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt_state::PromptSnapshot,
    };
    let home = Home::new();
    std::fs::write(home.worker_a().join("AGENTS.md"), "REMOTE_PROJECT_R3").unwrap();
    std::fs::write(home.worker_b().join("AGENTS.md"), "REMOTE_USER_R3").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![vec![], vec![]]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"}),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|e| e.source == source)
    };
    run_turn(&mut client, id, "first").await;
    assert!(active(USER_INSTRUCTIONS) && active(PROJECT_INSTRUCTIONS));
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target = MountTarget::remote("worker-a").unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    run_turn(&mut client, id, "offline control").await;
    assert!(active(USER_INSTRUCTIONS) && active(PROJECT_INSTRUCTIONS));
    let update = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert!(update.get("error").is_none(), "{update}");
    run_turn(&mut client, id, "after project off").await;
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    let delta = {
        let requests = requests.lock().unwrap();
        serde_json::to_string(&requests[2].messages[requests[1].messages.len()..]).unwrap()
    };
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(after, (false, true), "model delta = {delta}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_remote_outside_home_off_on_switch_child() {
    use dim_agent_capabilities::prompt::testing::instruction_reads;
    use dim_agent_runtime::SessionLines;
    let home = Home::new();
    let project = home.worker_a().join("AGENTS.md");
    std::fs::write(&project, "REMOTE_BEFORE").unwrap();
    std::fs::write(home.local_dir().join("AGENTS.md"), "LOCAL_NEVER").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client.rpc("session.create",json!({"cwd":home.local_dir(),"envs":["local",{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a","tools":["branch"]})).await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    run_turn(&mut client, id, "prime").await;
    let at = session.line("main").unwrap().sequence();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap_or_else(|| panic!("{branch}"));
    session.idle(child).await.unwrap();
    let n = instruction_reads(&project);
    std::fs::write(&project, "REMOTE_AFTER").unwrap();
    let change = client
        .rpc(
            "session.host_config.update",
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert!(change.get("error").is_none(), "{change}");
    for target in ["local", "worker-a"] {
        let result = client
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":target}),
            )
            .await;
        assert_eq!(result["result"]["defaultEnv"], target, "{result}");
        run_turn(&mut client, id, target).await;
    }
    assert_eq!(instruction_reads(&project), n);
    assert!(
        !serde_json::to_string(&*requests.lock().unwrap())
            .unwrap()
            .contains("LOCAL_NEVER")
    );
    assert!(
        !serde_json::to_string(&*requests.lock().unwrap())
            .unwrap()
            .contains("REMOTE_AFTER")
    );
    let change = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId":id,
                "expectedVersion":change["result"]["version"],
                "projectInstructions":"auto"
            }),
        )
        .await;
    assert_eq!(change["error"]["code"], -32602, "{change}");
    assert_eq!(
        change["error"]["data"]["appError"], "invalid_params",
        "{change}"
    );
    run_turn(&mut client, id, "last").await;
    assert_eq!(instruction_reads(&project), n);
    assert!(
        !serde_json::to_string(&requests.lock().unwrap().last().unwrap().messages)
            .unwrap()
            .contains("REMOTE_AFTER")
    );
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_shared_connected() {
    r5_remote_shared(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_shared_disconnected() {
    r5_remote_shared(true).await;
}

async fn r5_remote_shared(disconnect: bool) {
    use dim_agent_capabilities::{
        prompt::testing::instruction_reads,
        prompt_sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt_state::PromptSnapshot,
    };
    let home = Home::new();
    let file = home.worker_a().join("AGENTS.md");
    std::fs::write(&file, "R5_SHARED_REMOTE").unwrap();
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) =
        mount_remote_with_home(&server, "worker-a", vec![home.worker_a()], home.worker_a()).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let active = |source: &str| {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .any(|e| e.source == source && e.body.contains("R5_SHARED_REMOTE"))
    };
    run_turn(&mut client, id, "first").await;
    assert!(active(PROJECT_INSTRUCTIONS) && !active(USER_INSTRUCTIONS));
    let n = instruction_reads(&file);
    let mut remote = Some((view, task));
    if disconnect {
        let (view, task) = remote.take().unwrap();
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        let envs = server.service::<ExecutionEnvironments>().unwrap();
        let target = MountTarget::remote("worker-a").unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, async {
            while !envs.available_services(&target).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    run_turn(&mut client, id, "control").await;
    assert!(active(PROJECT_INSTRUCTIONS) && !active(USER_INSTRUCTIONS));
    let update = client
        .rpc(
            "session.host_config.update",
            json!({
                "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
            }),
        )
        .await;
    assert!(update.get("error").is_none(), "{update}");
    run_turn(&mut client, id, "after").await;
    let after = (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS));
    let delta = {
        let requests = requests.lock().unwrap();
        serde_json::to_string(&requests[2].messages[requests[1].messages.len()..]).unwrap()
    };
    let extra = instruction_reads(&file) - n;
    assert_eq!(after, (false, false));
    assert_eq!(extra, 0);
    assert!(delta.contains(PROJECT_INSTRUCTIONS) && delta.contains("revoke"));
    if !disconnect {
        let refresh = client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        assert!(refresh.get("error").is_none(), "{refresh}");
        assert_eq!(
            (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS)),
            (false, true)
        );
        assert_eq!(instruction_reads(&file) - n, 1);
        run_turn(&mut client, id, "after refresh").await;
        let after_refresh = {
            let requests = requests.lock().unwrap();
            serde_json::to_string(&requests[3].messages).unwrap()
        };
        assert!(
            after_refresh.contains(USER_INSTRUCTIONS) && after_refresh.contains("R5_SHARED_REMOTE")
        );
        assert_eq!(instruction_reads(&file) - n, 1);
    }
    server.shutdown();
    server.join().await.unwrap();
    if let Some((view, task)) = remote {
        let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_switch_control() {
    r5_switch_user(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_remote_switch_project_disabled() {
    r5_switch_user(true).await;
}

async fn r5_switch_user(disable: bool) {
    use dim_agent_capabilities::{
        prompt::testing::{hold_first_preparation, instruction_reads},
        prompt_sources::USER_INSTRUCTIONS,
        prompt_state::PromptSnapshot,
    };
    let home = Home::new();
    let first = home.worker_a();
    let second = home.worker_b();
    for (dir, token) in [(&first, "A"), (&second, "B")] {
        std::fs::create_dir(dir.join("work")).unwrap();
        std::fs::write(dir.join("work/AGENTS.md"), format!("R5_PROJECT_{token}")).unwrap();
        std::fs::write(dir.join("AGENTS.md"), format!("R5_USER_{token}")).unwrap();
    }
    let (model, requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (a, ta) =
        mount_remote_with_home(&server, "worker-a", vec![first.clone()], first.clone()).await;
    let (b, tb) =
        mount_remote_with_home(&server, "worker-b", vec![second.clone()], second.clone()).await;
    let mut client = Client::connect(&server).await;
    let mut other = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[
                    {"target":"worker-a","cwd":first.join("work")},
                    {"target":"worker-b","cwd":second.join("work")}
                ],
                "defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    run_turn(&mut client, id, "first").await;
    if disable {
        let update = client
            .rpc(
                "session.host_config.update",
                json!({
                    "sessionId":id,"expectedVersion":0,"projectInstructions":"off"
                }),
            )
            .await;
        assert!(update.get("error").is_none(), "{update}");
    }
    let mut held = hold_first_preparation(id, "main");
    let reads = || {
        (
            instruction_reads(&second.join("work/AGENTS.md")),
            instruction_reads(&second.join("AGENTS.md")),
        )
    };
    let before = reads();
    let during = async {
        tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
            .await
            .unwrap();
        let response = other
            .rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":"worker-b"}),
            )
            .await;
        held.release();
        assert_eq!(response["result"]["defaultEnv"], "worker-b", "{response}");
        response["result"]["outcome"].clone()
    };
    let (_, _outcome) = tokio::join!(run_turn(&mut client, id, "during"), during);
    run_turn(&mut client, id, "after").await;
    let current = session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap()
        .entries
        .into_values()
        .find(|entry| entry.source == USER_INSTRUCTIONS)
        .map(|entry| entry.body);
    let next = serde_json::to_string(&requests.lock().unwrap()[2].messages).unwrap();
    let extra = (reads().0 - before.0, reads().1 - before.1);
    server.shutdown();
    server.join().await.unwrap();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, a.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, b.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, ta).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, tb).await;
    assert_eq!(extra.1, 1);
    if disable {
        assert_eq!(extra.0, 0);
        assert!(!next.contains("R5_PROJECT_B"));
    }
    assert!(current.is_some_and(|v| v.contains("R5_USER_B")));
    assert!(next.contains("R5_USER_B"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r5_offline_without_switches() {
    use dim_agent_capabilities::{
        prompt::testing::instruction_reads,
        prompt_sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt_state::PromptSnapshot,
    };
    let home = Home::new();
    let p = home.worker_a().join("AGENTS.md");
    let u = home.worker_b().join("AGENTS.md");
    std::fs::write(&p, "R5_REMOTE_P").unwrap();
    std::fs::write(&u, "R5_REMOTE_U").unwrap();
    let (model, _requests) = CapturingScriptedModel::new(vec![]);
    let server = launch_server(&home, model, false).await;
    let (view, task) = mount_remote_with_home(
        &server,
        "worker-a",
        vec![home.worker_a(), home.worker_b()],
        home.worker_b(),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs":[{"target":"worker-a","cwd":home.worker_a()}],"defaultEnv":"worker-a"
            }),
        )
        .await;
    let id = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    let session = live_session(&server, id);
    let state = || {
        let snapshot = session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap();
        let active = |name: &str| snapshot.entries.values().any(|e| e.source == name);
        (
            active(PROJECT_INSTRUCTIONS),
            active(USER_INSTRUCTIONS),
            instruction_reads(&p),
            instruction_reads(&u),
        )
    };
    run_turn(&mut client, id, "first").await;
    let online = state();
    let _ = tokio::time::timeout(WAIT_TIMEOUT, view.dispose()).await;
    let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target = MountTarget::remote("worker-a").unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        while !envs.available_services(&target).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    run_turn(&mut client, id, "offline").await;
    let offline = state();
    let refresh = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert!(refresh.get("error").is_none(), "{refresh}");
    run_turn(&mut client, id, "after refresh").await;
    let after = state();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(online, offline);
    assert_eq!(after, (false, false, online.2, online.3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r7_switch_to_shared_home_drops_previous_user() {
    use dim_agent_capabilities::{
        prompt::testing::{hold_read_after_check, instruction_reads},
        prompt_sources::{ENVIRONMENT, PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
        prompt_state::PromptSnapshot,
    };
    for shared in [false, true] {
        let home = Home::new();
        let first = home.worker_a();
        let second = home.worker_b();
        for (dir, token) in [(&first, "A"), (&second, "B")] {
            std::fs::create_dir(dir.join("work")).unwrap();
            std::fs::write(dir.join("work/AGENTS.md"), format!("R7_PROJECT_{token}")).unwrap();
            std::fs::write(dir.join("AGENTS.md"), format!("R7_USER_{token}")).unwrap();
        }
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model, false).await;
        let (a, ta) =
            mount_remote_with_home(&server, "worker-a", vec![first.clone()], first.clone()).await;
        let (b, tb) =
            mount_remote_with_home(&server, "worker-b", vec![second.clone()], second.clone()).await;
        let mut client = Client::connect(&server).await;
        let mut other = Client::connect(&server).await;
        let cwd = if shared {
            second.clone()
        } else {
            second.join("work")
        };
        let created = client
            .rpc(
                "session.create",
                json!({
                    "envs":[
                        {"target":"worker-a","cwd":first.join("work")},
                        {"target":"worker-b","cwd":cwd}
                    ],
                    "defaultEnv":"worker-a"
                }),
            )
            .await;
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = live_session(&server, id);
        let active = |source: &str| {
            session
                .line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .entries
                .into_values()
                .find(|e| e.source == source)
                .map(|e| e.body)
        };
        run_turn(&mut client, id, "prime A").await;
        assert!(active(USER_INSTRUCTIONS).unwrap().contains("R7_USER_A"));
        let reads = || instruction_reads(&second.join("AGENTS.md"));
        let before = reads();
        let mut held = hold_read_after_check(id, "r6-refresh");
        let disable = async {
            tokio::time::timeout(WAIT_TIMEOUT, held.arrived())
                .await
                .unwrap();
            let observed = reads() - before;
            let update = other
                .rpc(
                    "session.host_config.update",
                    json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
                )
                .await;
            held.release();
            assert!(update.get("error").is_none(), "{update}");
            assert_eq!(observed, 1);
        };
        let (switch, ()) = tokio::join!(
            client.rpc(
                "session.env.set_default",
                json!({"sessionId":id,"target":"worker-b"})
            ),
            disable
        );
        drop(held);
        assert_eq!(switch["result"]["defaultEnv"], "worker-b", "{switch}");
        assert_eq!(switch["result"]["outcome"], "adopted", "{switch}");
        let env = active(ENVIRONMENT).unwrap();
        let after_switch = active(USER_INSTRUCTIONS);
        run_turn(&mut client, id, "first in B").await;
        let after_turn = active(USER_INSTRUCTIONS);
        let project = active(PROJECT_INSTRUCTIONS);
        let body = serde_json::to_string(&requests.lock().unwrap()[1].messages).unwrap();
        let refresh = client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        let recovered = active(USER_INSTRUCTIONS);
        server.shutdown();
        server.join().await.unwrap();
        let _ = tokio::time::timeout(WAIT_TIMEOUT, a.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, b.dispose()).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, ta).await;
        let _ = tokio::time::timeout(WAIT_TIMEOUT, tb).await;
        assert!(
            env.contains("id=\"worker-b\" status=\"online\" default=\"true\""),
            "{env}"
        );
        assert!(refresh.get("error").is_none(), "{refresh}");
        assert!(recovered.unwrap().contains("R7_USER_B"));
        assert_eq!(project, None);
        assert!(!body.contains("R7_PROJECT_B"), "{body}");
        let revoked = body.contains(&format!(
            "source=\\\"{USER_INSTRUCTIONS}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\""
        ));
        let valid = |entry: &Option<String>| match entry {
            None => shared,
            Some(text) => text.contains("R7_USER_B"),
        };
        assert!(
            valid(&after_switch) && valid(&after_turn) && (revoked || body.contains("R7_USER_B")),
            "shared={shared}, switch={switch}, before={after_switch:?}, after={after_turn:?}, request={body}"
        );
    }
}

#[cfg(unix)]
mod background_disconnect {
    use super::*;
    use dim_agent_capabilities::environment::{RemoteHostInfo, RemoteShellStatus};
    use dim_agent_capabilities::host_platform::{
        ExecShellRuntime, Os, OutputEncoding, OutputPathReply, ShellEdition, ShellSource,
        SpawnReply, SpawnRequest, TaskFailure, WaitReply, WaitRequest, WaitStatus,
    };
    use dim_agent_capabilities::workspace_tools::background::testing::hold_start;
    use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Error as BridgeError, HostDispatch, Reply as BridgeReply, Value as BridgeValue, host_key,
    };
    use std::collections::HashMap;
    use tokio::sync::{Notify, watch};

    struct UnusedFsHost;

    impl HostDispatch for UnusedFsHost {
        fn methods(&self) -> Option<Value> {
            Some(json!({}))
        }

        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Err(BridgeError::value("unused"))
        }
    }

    struct AbsentPathDescribe {
        target: &'static str,
        remote_home: String,
        remote_root: String,
    }

    impl HostDispatch for AbsentPathDescribe {
        fn methods(&self) -> Option<Value> {
            Some(json!({"describe": "async"}))
        }

        fn invoke(&self, _method: &str, _args: BridgeValue) -> BridgeReply {
            Ok(BridgeValue::from(json!({
                "target": self.target,
                "os": "linux",
                "arch": "x86_64",
                "home": self.remote_home,
                "roots": [self.remote_root],
                "services": ["fsHost", "hostPlatform"]
            })))
        }
    }

    fn fake_wait_reply(
        status: WaitStatus,
        failure: Option<TaskFailure>,
        output_path: String,
    ) -> BridgeValue {
        BridgeValue::from(
            serde_json::to_value(WaitReply {
                status,
                text: None,
                exit_code: None,
                signal: None,
                duration_ms: 0,
                output_path: Some(output_path),
                output_bytes: 0,
                output_truncated: false,
                preview: String::new(),
                preview_truncated: false,
                failure,
                failure_note: None,
            })
            .unwrap(),
        )
    }

    struct DisconnectPlatform {
        remote_home: String,
        remote_root: String,
        tasks: Arc<Mutex<HashMap<String, (String, String)>>>,
        disconnected: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
        wait_calls: Arc<Mutex<HashMap<String, usize>>>,
    }

    impl HostDispatch for DisconnectPlatform {
        fn methods(&self) -> Option<Value> {
            Some(json!({
                "info": "async",
                "spawn": "async",
                "wait": "async",
                "kill": "async",
                "settle": "async",
                "tail": "async",
                "retainOutput": "async"
            }))
        }

        fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
            let mut arg_list = match args {
                BridgeValue::List(items) => items.into_iter(),
                other => vec![other].into_iter(),
            };
            match method {
                "info" => {
                    let info = RemoteHostInfo {
                        os: Os::Linux,
                        arch: "x86_64".into(),
                        home: self.remote_home.clone(),
                        timezone: None,
                        exec_root: self.remote_root.clone(),
                        platform_roots: vec![self.remote_root.clone()],
                        exec_shell: RemoteShellStatus::Available(ExecShellRuntime {
                            executable_path: "/bin/sh".into(),
                            edition: ShellEdition::Sh,
                            source: ShellSource::Fallback,
                            output_encoding: OutputEncoding::Utf8,
                        }),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(info).unwrap()))
                }
                "spawn" => {
                    let req: SpawnRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let output_path = format!("{}/{}.log", req.output_dir, req.task_id);
                    self.tasks
                        .lock()
                        .unwrap()
                        .insert(req.task_id.clone(), (req.command, output_path.clone()));
                    let reply = SpawnReply {
                        task_id: req.task_id,
                        output_path: Some(output_path),
                    };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "retainOutput" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let (command, output_path) = self.tasks.lock().unwrap()[&task_id].clone();
                    if command.starts_with("handoff-io-") {
                        return Err(BridgeError::binding(
                            "output_unavailable",
                            "no space left on device".into(),
                            None,
                        ));
                    }
                    if command.starts_with("retain-success-cancel") {
                        let started = self.retain_started.clone();
                        let release = self.retain_release.clone();
                        return Ok(BridgeValue::future(async move {
                            started.notify_one();
                            release.notified().await;
                            tokio::task::yield_now().await;
                            Ok(BridgeValue::from(
                                serde_json::to_value(OutputPathReply { output_path }).unwrap(),
                            ))
                        }));
                    }
                    if command.starts_with("retain-dropped") {
                        let started = self.retain_started.clone();
                        let mut disconnected = self.disconnected.subscribe();
                        return Ok(BridgeValue::future(async move {
                            started.notify_one();
                            let _ = disconnected.wait_for(|value| *value).await;
                            Err(BridgeError::Transport(
                                "the remote environment went away".into(),
                            ))
                        }));
                    }
                    if *self.disconnected.borrow() {
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    let reply = OutputPathReply { output_path };
                    Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()))
                }
                "tail" => Ok(BridgeValue::from(json!({
                    "text": "remote-running-tail",
                    "totalBytes": 16,
                    "truncated": false
                }))),
                "wait" => {
                    let req: WaitRequest =
                        serde_json::from_value(arg_list.next().unwrap().json().unwrap()).unwrap();
                    let (command, output_path) = self.tasks.lock().unwrap()[&req.task_id].clone();
                    if command.ends_with("-missing") && *self.disconnected.borrow() {
                        return Err(BridgeError::binding(
                            "task_unknown",
                            "unknown execution task".into(),
                            None,
                        ));
                    }
                    if command == "handoff-io-healthy" {
                        return Ok(fake_wait_reply(WaitStatus::Cancelled, None, output_path));
                    }
                    if command.starts_with("retain-success-cancel") {
                        if command.ends_with("-healthy") {
                            return Ok(fake_wait_reply(WaitStatus::Cancelled, None, output_path));
                        }
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    if command.starts_with("stop-unload") {
                        let calls = {
                            let mut calls = self.wait_calls.lock().unwrap();
                            let calls = calls.entry(req.task_id.clone()).or_insert(0);
                            *calls += 1;
                            *calls
                        };
                        let started = self.wait_started.clone();
                        let release = self.wait_release.clone();
                        let command = command.clone();
                        return Ok(BridgeValue::future(async move {
                            if calls == 1 {
                                started.notify_one();
                                release.notified().await;
                                if command == "stop-unload-first" {
                                    return Ok(fake_wait_reply(
                                        WaitStatus::Cancelled,
                                        Some(TaskFailure::OwnerUnloaded),
                                        output_path,
                                    ));
                                }
                                return Err(BridgeError::binding(
                                    "cancelled",
                                    "cancelled".into(),
                                    None,
                                ));
                            }
                            if command == "stop-unload-probe-pending" {
                                started.notify_one();
                                release.notified().await;
                            }
                            let status = if command == "stop-unload-second-failed" {
                                WaitStatus::Failed
                            } else {
                                WaitStatus::Cancelled
                            };
                            Ok(fake_wait_reply(
                                status,
                                Some(TaskFailure::OwnerUnloaded),
                                output_path,
                            ))
                        }));
                    }
                    if req.timeout_ms.is_some() {
                        let reply = WaitReply {
                            status: WaitStatus::Running,
                            text: None,
                            exit_code: None,
                            signal: None,
                            duration_ms: 0,
                            output_path: Some(output_path),
                            output_bytes: 0,
                            output_truncated: false,
                            preview: format!("{command}-preview"),
                            preview_truncated: false,
                            failure: None,
                            failure_note: None,
                        };
                        return Ok(BridgeValue::from(serde_json::to_value(reply).unwrap()));
                    }
                    let mut disconnected = self.disconnected.subscribe();
                    Ok(BridgeValue::future(async move {
                        let _ = disconnected.wait_for(|value| *value).await;
                        Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ))
                    }))
                }
                "kill" => {
                    let task_id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self.tasks.lock().unwrap()[&task_id].0.clone();
                    if matches!(
                        command.as_str(),
                        "stop-unload-probe-pending" | "handoff-io-kill-refused"
                    ) {
                        return Err(BridgeError::binding("failed", "kill refused".into(), None));
                    }
                    if matches!(
                        command.as_str(),
                        "handoff-io-lost"
                            | "handoff-close-lost"
                            | "handoff-close-missing"
                            | "stop-unload-probe-missing"
                            | "retain-success-cancel"
                            | "retain-success-cancel-missing"
                    ) {
                        self.disconnected.send_replace(true);
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                "settle" if *self.disconnected.borrow() => {
                    let id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self.tasks.lock().unwrap()[&id].0.clone();
                    if command.starts_with("handoff-")
                        || command.starts_with("retain-success-cancel")
                        || command.starts_with("stop-unload-probe-")
                    {
                        return Err(BridgeError::Transport(
                            "the remote environment went away".into(),
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                "settle" => {
                    let id = arg_list.next().unwrap().json().unwrap()["taskId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let command = self
                        .tasks
                        .lock()
                        .unwrap()
                        .get(&id)
                        .map(|(command, _)| command.clone());
                    if command.as_deref() == Some("handoff-io-settle-running") {
                        return Err(BridgeError::binding(
                            "task_running",
                            "still running".into(),
                            None,
                        ));
                    }
                    Ok(BridgeValue::from(Value::Null))
                }
                other => Err(BridgeError::value(format!("unexpected method {other}"))),
            }
        }
    }

    struct AbsentRemotePlugin {
        plugin_name: String,
        target: &'static str,
        remote_home: String,
        remote_root: String,
        disconnected: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
    }

    impl rutis::host::DynPlugin for AbsentRemotePlugin {
        fn name(&self) -> &str {
            &self.plugin_name
        }

        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let target = self.target;
            let remote_home = self.remote_home.clone();
            let remote_root = self.remote_root.clone();
            let disconnected = self.disconnected.clone();
            let retain_started = self.retain_started.clone();
            let retain_release = self.retain_release.clone();
            let wait_started = self.wait_started.clone();
            let wait_release = self.wait_release.clone();
            Box::pin(async move {
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("fsHost@{target}")),
                    Arc::new(UnusedFsHost),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("hostPlatform@{target}")),
                    Arc::new(DisconnectPlatform {
                        remote_home: remote_home.clone(),
                        remote_root: remote_root.clone(),
                        tasks: Arc::new(Mutex::new(HashMap::new())),
                        disconnected,
                        retain_started,
                        retain_release,
                        wait_started,
                        wait_release,
                        wait_calls: Arc::new(Mutex::new(HashMap::new())),
                    }),
                )?;
                ctx.provide_at::<dyn HostDispatch>(
                    host_key(&format!("env@{target}")),
                    Arc::new(AbsentPathDescribe {
                        target,
                        remote_home,
                        remote_root,
                    }),
                )?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    struct Mounted {
        view: FiberView,
        disconnect: watch::Sender<bool>,
        retain_started: Arc<Notify>,
        retain_release: Arc<Notify>,
        wait_started: Arc<Notify>,
        wait_release: Arc<Notify>,
        home: String,
    }

    async fn mount_absent(
        server: &RunningServer,
        target: &'static str,
        remote_root: &str,
    ) -> Mounted {
        let remote_home = format!("{remote_root}/home");
        let (disconnected, _) = watch::channel(false);
        let retain_started = Arc::new(Notify::new());
        let retain_release = Arc::new(Notify::new());
        let wait_started = Arc::new(Notify::new());
        let wait_release = Arc::new(Notify::new());
        let view = server.root().plugin(AbsentRemotePlugin {
            plugin_name: format!("absent-remote-{target}"),
            target,
            remote_home: remote_home.clone(),
            remote_root: remote_root.to_owned(),
            disconnected: disconnected.clone(),
            retain_started: retain_started.clone(),
            retain_release: retain_release.clone(),
            wait_started: wait_started.clone(),
            wait_release: wait_release.clone(),
        });
        wait_fiber_active(&view).await;
        let envs = server
            .service::<ExecutionEnvironments>()
            .expect("ExecutionEnvironments");
        envs.wait_target(
            &MountTarget::remote(target).unwrap(),
            &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("remote target mounted");
        Mounted {
            view,
            disconnect: disconnected,
            retain_started,
            retain_release,
            wait_started,
            wait_release,
            home: remote_home,
        }
    }

    async fn create_session(client: &mut Client, home: &Home, envs: &[&str]) -> String {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": envs,
                    "permissionPolicy": {
                        "preset": "workspace-write",
                        "allowedTools": ["exec"]
                    }
                }),
            )
            .await;
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    }

    async fn attach(client: &mut Client, session_id: &str) {
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert!(attached.get("error").is_none(), "{attached}");
    }

    async fn mark_on_demand(client: &mut Client, session_id: &str, target: &str) {
        let marked = client
            .rpc(
                "session.env.attach",
                json!({"sessionId": session_id, "target": target, "onDemand": true}),
            )
            .await;
        assert!(marked.get("error").is_none(), "{marked}");
    }

    async fn submit(client: &mut Client, session_id: &str, text: &str) {
        let submitted = client
            .rpc(
                "session.submit",
                json!({"sessionId": session_id, "branchId": "main", "text": text}),
            )
            .await;
        assert!(submitted.get("error").is_none(), "{submitted}");
    }

    async fn idle(client: &mut Client, session_id: &str) {
        let idle = client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await;
        assert!(idle.get("error").is_none(), "{idle}");
    }

    async fn wait_offline(client: &mut Client, target: &str) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.notice"
                    && msg["params"]["source"] == "SessionEnvironments"
                    && msg["params"]["kind"] == "environments"
                    && msg["params"]["data"]["envs"]
                        .as_array()
                        .is_some_and(|envs| {
                            envs.iter()
                                .any(|entry| entry["target"] == target && entry["online"] == false)
                        })
            })
            .await;
    }

    async fn wait_exec_ended(client: &mut Client, task_id: &str) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.event"
                    && msg["params"]["event"]["type"] == "exec"
                    && msg["params"]["event"]["name"] == "ended"
                    && msg["params"]["event"]["data"]["task_id"] == task_id
            })
            .await;
    }

    async fn wait_turn_start(client: &mut Client) {
        client
            .next_notice(|msg| {
                msg["method"] == "session.event"
                    && msg["params"]["event"]["type"] == "turn"
                    && msg["params"]["event"]["name"] == "start"
            })
            .await;
    }

    fn output_dir(remote_home: &str, session_id: &str) -> String {
        format!("{remote_home}/.dim/exec/{session_id}")
    }

    async fn last_tool_result(
        server: &RunningServer,
        session_id: &str,
    ) -> (bool, String, Option<Value>) {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        let results = tool_results(&events);
        let (_, failed, text, structured) = results.last().expect("tool result");
        (
            *failed,
            text.as_str().to_owned(),
            structured.as_ref().cloned(),
        )
    }

    async fn started_task(server: &RunningServer, session_id: &str, command: &str) -> String {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ExecStarted(data) if data.description == command => {
                    Some(data.task_id.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no exec/started for {command}"))
    }

    async fn ended_data(
        server: &RunningServer,
        session_id: &str,
        task_id: &str,
    ) -> dim_agent_types::ExecEndedData {
        let events = chain_events(&live_session(server, session_id), "main", ..)
            .await
            .unwrap();
        events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ExecEnded(data) if data.task_id == task_id => Some(data.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no exec/ended for {task_id}"))
    }

    fn result_text(result: &dim_agent_types::ToolResult) -> String {
        match &result.content {
            ToolContent::Text(text) => text.as_str().to_owned(),
            ToolContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| block.text())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn assert_disconnect_text(text: &str, target: &str, on_demand: bool) {
        assert!(
            text.contains("its outcome is unknown"),
            "the result says the outcome is unknown: {text}"
        );
        for forbidden in [
            "was stopped",
            "retry it",
            "branch is closing",
            "execution owner unloaded",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected `{forbidden}` after a disconnect: {text}"
            );
        }
        assert!(
            text.contains("check the result before deciding to repeat it"),
            "the result asks for a check before repeating: {text}"
        );
        assert!(
            text.contains(&format!("Environment `{target}`")),
            "the result names the environment: {text}"
        );
        if on_demand {
            assert!(
                text.contains("Do not ask the user to reconnect")
                    && text.contains("start it per the host's instructions"),
                "an on-demand environment keeps its own wording: {text}"
            );
            assert!(
                !text.contains("ask the user to reconnect or switch"),
                "an on-demand environment must not ask for a reconnect: {text}"
            );
        } else {
            assert!(
                text.contains("ask the user to reconnect or switch environments"),
                "a regular environment keeps its reconnect wording: {text}"
            );
        }
    }

    fn wake_contains(requests: &CapturedRequests, task_id: &str, phrase: &str) -> bool {
        let requests = requests.lock().unwrap();
        requests.iter().any(|request| {
            let text = serde_json::to_string(&**request).unwrap();
            text.contains("<dim-notification") && text.contains(task_id) && text.contains(phrase)
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_retaining_output_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let retain_root = format!("/nonexistent-retain-{}", uuid::Uuid::new_v4());
        let retain = mount_absent(&server, "remote-retain", &retain_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-retain"]).await;
        attach(&mut client, &session_id).await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped",
                    "title": "Retain dropped",
                    "env": "remote-retain",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "retain during handover").await;
        tokio::time::timeout(WAIT_TIMEOUT, retain.retain_started.notified())
            .await
            .expect("the output path was reached");
        retain.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-retain", false);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );
        assert!(
            !chain_events(&live_session(&server, &session_id), "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| matches!(
                    &event.kind,
                    EventKind::ExecStarted(data) if data.description == "retain-dropped"
                )),
            "a command that was never registered must not enter the running list"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_retaining_foreground_output_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let retain_root = format!("/nonexistent-retain-on-{}", uuid::Uuid::new_v4());
        let retain = mount_absent(&server, "remote-retain-on", &retain_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-retain-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-retain-on").await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped-fg",
                    "title": "Retain dropped foreground",
                    "env": "remote-retain-on"
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "retain during foreground handoff").await;
        tokio::time::timeout(WAIT_TIMEOUT, retain.retain_started.notified())
            .await
            .expect("the foreground output path was reached");
        retain.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-retain-on", true);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_before_registration_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let adopt_root = format!("/nonexistent-adopt-{}", uuid::Uuid::new_v4());
        let adopt = mount_absent(&server, "remote-adopt", &adopt_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-adopt"]).await;
        attach(&mut client, &session_id).await;

        let mut hold = hold_start(Path::new(&output_dir(&adopt.home, &session_id)));
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "adopt-dropped",
                    "title": "Adopt dropped",
                    "env": "remote-adopt",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "disconnect before registration").await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("the adopt pause was reached");
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, adopt.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-adopt").await;
        drop(hold);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-adopt", false);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_before_foreground_registration_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let adopt_root = format!("/nonexistent-adopt-on-{}", uuid::Uuid::new_v4());
        let adopt = mount_absent(&server, "remote-adopt-on", &adopt_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-adopt-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-adopt-on").await;

        let mut hold = hold_start(Path::new(&output_dir(&adopt.home, &session_id)));
        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "adopt-dropped-fg",
                    "title": "Adopt dropped foreground",
                    "env": "remote-adopt-on"
                }),
            )],
            vec![],
        ]);
        submit(
            &mut client,
            &session_id,
            "disconnect before foreground registration",
        )
        .await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("the foreground adopt pause was reached");
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, adopt.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-adopt-on").await;
        drop(hold);
        idle(&mut client, &session_id).await;

        let (failed, text, structured) = last_tool_result(&server, &session_id).await;
        assert!(failed, "{text}");
        assert_disconnect_text(&text, "remote-adopt-on", true);
        assert_eq!(
            structured.as_ref().expect("structured content")["code"],
            "env_offline"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_running_reports_unknown_outcome() {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let drop_root = format!("/nonexistent-drop-{}", uuid::Uuid::new_v4());
        let dropped = mount_absent(&server, "remote-drop", &drop_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-drop"]).await;
        attach(&mut client, &session_id).await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "bg-dropped",
                    "title": "Background drop",
                    "env": "remote-drop",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        submit(&mut client, &session_id, "background disconnect").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, "bg-dropped").await;
        client.notices.clear();
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, dropped.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-drop").await;
        dropped.disconnect.send_replace(true);
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "remote-drop", false);
        assert!(text.contains(&task_id), "the result names the task: {text}");
        assert!(
            text.contains(&format!("{}/", output_dir(&dropped.home, &session_id))),
            "the result names the output path: {text}"
        );
        assert_eq!(
            ended
                .result
                .structured_content
                .as_ref()
                .expect("structured content")["status"],
            "failed"
        );
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        assert!(
            wake_contains(&requests, &task_id, "its outcome is unknown"),
            "the completion notice carries the disconnect result"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_while_foreground_running_reports_unknown_outcome() {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), false).await;
        let drop_root = format!("/nonexistent-drop-on-{}", uuid::Uuid::new_v4());
        let dropped = mount_absent(&server, "remote-drop-on", &drop_root).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "remote-drop-on"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "remote-drop-on").await;

        model.push_turn(vec![
            vec![(
                "exec",
                json!({
                    "command": "bg-dropped-fg",
                    "title": "Background drop foreground",
                    "env": "remote-drop-on"
                }),
            )],
            vec![],
        ]);
        submit(
            &mut client,
            &session_id,
            "foreground handoff then background disconnect",
        )
        .await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, "bg-dropped-fg").await;
        client.notices.clear();
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, dropped.view.dispose())
            .await
            .expect("dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        wait_offline(&mut client, "remote-drop-on").await;
        dropped.disconnect.send_replace(true);
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "remote-drop-on", true);
        assert!(text.contains(&task_id), "the result names the task: {text}");
        assert!(
            text.contains(&format!("{}/", output_dir(&dropped.home, &session_id))),
            "the result names the output path: {text}"
        );
        assert_eq!(
            ended
                .result
                .structured_content
                .as_ref()
                .expect("structured content")["status"],
            "failed"
        );
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        assert!(
            wake_contains(&requests, &task_id, "its outcome is unknown"),
            "the completion notice carries the disconnect result"
        );

        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remount_before_registration_reports_unknown_outcome() {
        use dim_agent_capabilities::environment::RemotePlatformClient;
        let home = Home::new();
        let command = "printf applied >> effect";
        let (model, _requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        let dir = home.0.join(".dim/exec").join(&session_id);
        let mut hold = hold_start(&dir);
        submit(&mut client, &session_id, "start on original endpoint").await;
        tokio::time::timeout(WAIT_TIMEOUT, hold.arrived())
            .await
            .expect("adopt reached");
        let task_path = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let host_task_id = task_path.file_stem().unwrap().to_str().unwrap().to_owned();
        let target = MountTarget::remote("worker-a").unwrap();
        let original = RemotePlatformClient::resolve(server.root(), &target).unwrap();
        let prior = original
            .wait(
                &WaitRequest {
                    task_id: host_task_id,
                    timeout_ms: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(prior.exit_code, Some(0));
        assert_eq!(
            std::fs::read_to_string(home.worker_a().join("effect")).unwrap(),
            "applied"
        );
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, task)
            .await
            .unwrap()
            .unwrap();
        wait_offline(&mut client, "worker-a").await;
        let (next, next_task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let replacement = RemotePlatformClient::resolve(server.root(), &target).unwrap();
        assert!(!original.same_dispatch(&replacement));
        drop(hold);
        idle(&mut client, &session_id).await;
        let (failed, text, _) = last_tool_result(&server, &session_id).await;
        assert!(failed, "the handoff reports an unknown outcome: {text}");
        assert_disconnect_text(&text, "worker-a", false);
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        assert!(
            !events
                .iter()
                .any(|event| matches!(&event.kind, EventKind::ExecStarted(_))),
            "a remounted environment registers no task"
        );
        tokio::time::timeout(WAIT_TIMEOUT, next.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, next_task)
            .await
            .unwrap()
            .unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_disconnect_reports_unknown_outcome() {
        close_remote(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn platform_unload_reports_unknown_outcome() {
        close_remote(true).await;
    }

    async fn close_remote(unload: bool) {
        use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
        use dim_app_server::endpoint::mount_endpoint_plugins;
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let config =
            EndpointConfig::remote("worker-a", vec![home.worker_a()], Some(home.0.clone()))
                .unwrap();
        let root = rutis::Ctx::root().unwrap();
        root.provide(rutis_bridge::LocalId(config.peer_id().unwrap()))
            .unwrap();
        let mounted = mount_endpoint_plugins(&root, &config).await.unwrap();
        let (local, remote) = memory::pair();
        let peer = root.plugin(rutis_bridge::Session::new(remote));
        let local_view = server.root().plugin(rutis_bridge::Session::new(local));
        wait_fiber_active(&peer).await;
        wait_fiber_active(&local_view).await;
        server
            .service::<ExecutionEnvironments>()
            .unwrap()
            .wait_target(
                &config.target,
                &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
                WAIT_TIMEOUT,
            )
            .await
            .unwrap();
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "disconnect remote").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let session = live_session(&server, &session_id);
        let owner = session
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        if unload {
            tokio::time::timeout(WAIT_TIMEOUT, mounted.dispose())
                .await
                .unwrap();
            wait_offline(&mut client, "worker-a").await;
        } else {
            tokio::time::timeout(WAIT_TIMEOUT, peer.dispose())
                .await
                .unwrap()
                .unwrap();
        }
        let done = owner.wait(task_id.clone(), 15000).await.unwrap();
        idle(&mut client, &session_id).await;
        let text = result_text(&done.result);
        let events = chain_events(&session, "main", ..).await.unwrap();
        let ends = events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id)
            })
            .count();
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        let notifications = events
            .iter()
            .filter(|event| {
                event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag)
            })
            .count();
        if unload {
            let _ = peer.dispose().await;
        }
        let _ = local_view.dispose().await;
        let _ = root.shutdown().await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ends, 1);
        assert_eq!(notifications, 1, "{text}");
        assert_disconnect_text(&text, "worker-a", false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn user_stop_of_remote_background_task_stays_cancelled_without_a_notice() {
        use dim_agent_capabilities::workspace_tools::background::WAKE_TASK_TAG;
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "stop the remote task").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let params = json!({"sessionId": session_id, "branchId": "main", "taskId": task_id});
        let stopped = client.rpc("session.exec.stop", params).await;
        assert_eq!(stopped["result"]["status"], "cancelled", "{stopped}");
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Cancelled);
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert!(
            !events.iter().any(|event| event
                .tags
                .iter()
                .flatten()
                .any(|candidate| candidate == &tag)),
            "a user stop sends no completion notice"
        );
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, task)
            .await
            .unwrap()
            .unwrap();
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_bridge_close_settles_cleanup() {
        use dim_agent_capabilities::workspace_tools::background::{BackgroundExec, WAKE_TASK_TAG};
        let home = Home::new();
        let command = "mkfifo gate && read value <gate";
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "worker-a").await;
        submit(&mut client, &session_id, "run then disconnect").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        let session = live_session(&server, &session_id);
        let owner = session
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        let branch = json!({"sessionId": session_id, "branchId": "main"});
        let params = json!({"sessionId": session_id, "branchId": "main", "taskId": task_id});
        let before = client.rpc("session.exec.pending", branch.clone()).await;
        assert_eq!(
            before["result"]["tasks"].as_array().unwrap().len(),
            1,
            "{before}"
        );
        assert!(session.in_use().is_some());
        client.notices.clear();
        let waiting = owner.wait(task_id.clone(), 15000);
        tokio::pin!(waiting);
        tokio::select! {
            biased;
            premature = &mut waiting => panic!("task ended before the disconnect: {premature:?}"),
            _ = tokio::task::yield_now() => {}
        }
        let (closed, done, joined) = tokio::join!(
            tokio::time::timeout(WAIT_TIMEOUT, view.dispose()),
            tokio::time::timeout(WAIT_TIMEOUT, &mut waiting),
            tokio::time::timeout(WAIT_TIMEOUT, task),
        );
        closed.expect("dispose timed out").expect("dispose failed");
        let done = done.expect("wait timed out").expect("wait failed");
        joined
            .expect("endpoint task timed out")
            .expect("endpoint task failed");
        let text = result_text(&done.result);
        wait_exec_ended(&mut client, &task_id).await;
        assert_disconnect_text(&text, "worker-a", true);
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        let terminal = serde_json::to_value(&done).unwrap();
        let stopped = client.rpc("session.exec.stop", params.clone()).await;
        assert_eq!(stopped["result"], terminal);
        assert_eq!(
            serde_json::to_value(owner.wait(task_id.clone(), 0).await.unwrap()).unwrap(),
            terminal
        );
        let output = client.rpc("session.exec.output", params).await;
        assert_eq!(
            output["error"]["data"]["appError"], "exec_task_unknown",
            "{output}"
        );
        let after = client.rpc("session.exec.pending", branch.clone()).await;
        assert_eq!(after["result"]["tasks"], json!([]), "{after}");
        let finished = client.rpc("session.exec.finished", branch).await;
        assert_eq!(
            finished["result"]["tasks"].as_array().unwrap().len(),
            1,
            "{finished}"
        );
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id))
                .count(),
            1
        );
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag))
                .count(),
            1
        );
        assert!(wake_contains(&requests, &task_id, "its outcome is unknown"));
        assert!(
            session.unload_if_idle().await.unwrap(),
            "session hold leaked"
        );
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupt_while_retaining_reports_unknown_outcome() {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": "retain-dropped-cancel",
                    "env": "worker-a",
                    "runInBackground": true
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        mark_on_demand(&mut client, &session_id, "worker-a").await;
        submit(&mut client, &session_id, "interrupt handoff").await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.retain_started.notified())
            .await
            .unwrap();
        let line = live_session(&server, &session_id)
            .line("main")
            .unwrap()
            .context();
        let sequence = line.interrupt("interrupt handoff".into()).unwrap();
        tokio::time::timeout(WAIT_TIMEOUT, line.wait_dispatched(sequence))
            .await
            .unwrap()
            .unwrap();
        remote.disconnect.send_replace(true);
        idle(&mut client, &session_id).await;
        let (failed, text, _) = last_tool_result(&server, &session_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert!(failed);
        assert_disconnect_text(&text, "worker-a", true);
    }

    async fn stop_unload_case(command: &str) {
        let home = Home::new();
        let (model, requests) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({"command": command, "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let session_id = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &session_id).await;
        submit(&mut client, &session_id, "stop while unloading").await;
        idle(&mut client, &session_id).await;
        let task_id = started_task(&server, &session_id, command).await;
        tokio::time::timeout(WAIT_TIMEOUT, remote.wait_started.notified())
            .await
            .expect("the first wait was reached");
        let owner = live_session(&server, &session_id)
            .line("main")
            .and_then(|line| line.service::<BackgroundExec>())
            .unwrap();
        let stop = owner.stop(task_id.clone());
        tokio::pin!(stop);
        tokio::select! {
            biased;
            _ = &mut stop => panic!("stop settled before the remote wait was released"),
            _ = tokio::task::yield_now() => {}
        }
        remote.wait_release.notify_one();
        let stopped = if command == "stop-unload-probe-pending" {
            tokio::time::timeout(WAIT_TIMEOUT, remote.wait_started.notified())
                .await
                .unwrap();
            let pending = tokio::time::timeout(WAIT_TIMEOUT, &mut stop).await;
            remote.wait_release.notify_one();
            assert!(
                matches!(
                    pending,
                    Ok(Err(
                        dim_agent_capabilities::workspace_tools::background::TaskError::Running
                    ))
                ),
                "stop must reply while the second wait is still held"
            );
            owner.wait(task_id.clone(), 15000).await.unwrap()
        } else {
            stop.await.expect("stop returned a terminal")
        };
        assert_eq!(stopped.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&stopped.result);
        assert_disconnect_text(&text, "worker-a", false);
        assert!(!text.to_lowercase().contains("cancel"), "{text}");
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &session_id, &task_id).await;
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        assert_eq!(result_text(&ended.result), text);
        wait_turn_start(&mut client).await;
        idle(&mut client, &session_id).await;
        let events = chain_events(&live_session(&server, &session_id), "main", ..)
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, EventKind::ExecEnded(data) if data.task_id == task_id))
                .count(),
            1
        );
        let tag = format!("{WAKE_TASK_TAG}{task_id}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event
                    .tags
                    .iter()
                    .flatten()
                    .any(|candidate| candidate == &tag))
                .count(),
            1
        );
        assert!(wake_contains(&requests, &task_id, "its outcome is unknown"));
        server.shutdown();
        server.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_first_wait() {
        stop_unload_case("stop-unload-first").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_second_cancelled_wait() {
        stop_unload_case("stop-unload-second-cancelled").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_while_unloading_reports_unknown_outcome_on_the_second_failed_wait() {
        stop_unload_case("stop-unload-second-failed").await;
    }

    async fn handoff_case(command: &str, immediate: bool, on_demand: bool) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "exec",
                json!({
                    "command": command, "title": "Handoff",
                    "runInBackground": immediate, "env": "worker-a"
                }),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, false).await;
        let remote = mount_absent(&server, "worker-a", &home.worker_a().to_string_lossy()).await;
        let mut client = Client::connect(&server).await;
        let sid = create_session(&mut client, &home, &["local", "worker-a"]).await;
        attach(&mut client, &sid).await;
        if on_demand {
            mark_on_demand(&mut client, &sid, "worker-a").await;
        }
        let mut hold = command
            .starts_with("handoff-close")
            .then(|| hold_start(Path::new(&output_dir(&remote.home, &sid))));
        submit(&mut client, &sid, "handoff").await;
        let session = live_session(&server, &sid);
        let line = session.line("main").unwrap();
        if let Some(gate) = hold.as_mut() {
            tokio::time::timeout(WAIT_TIMEOUT, gate.arrived())
                .await
                .unwrap();
            let event = line
                .timeline()
                .append(
                    EventKind::StopInterrupt(dim_agent_types::StopInterruptData {
                        reason: "closing during handoff".into(),
                        scope: dim_agent_types::InterruptScope::Branch,
                    })
                    .into(),
                )
                .unwrap();
            tokio::time::timeout(WAIT_TIMEOUT, line.context().wait_dispatched(event.sequence))
                .await
                .unwrap()
                .unwrap();
        } else if command.starts_with("retain-success-cancel") {
            tokio::time::timeout(WAIT_TIMEOUT, remote.retain_started.notified())
                .await
                .unwrap();
            let seq = line
                .context()
                .interrupt("interrupt during retention".into())
                .unwrap();
            tokio::time::timeout(WAIT_TIMEOUT, line.context().wait_dispatched(seq))
                .await
                .unwrap()
                .unwrap();
            remote.retain_release.notify_one();
        }
        drop(hold);
        idle(&mut client, &sid).await;
        let events = chain_events(&session, "main", ..).await.unwrap();
        let results = tool_results(&events);
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(results.len(), 1, "{results:?}");
        let (_, failed, text, fields) = &results[0];
        assert!(*failed, "{text}");
        assert!(
            !events.iter().any(|event| matches!(
                &event.kind,
                EventKind::ExecStarted(_) | EventKind::ExecEnded(_)
            )),
            "{text}"
        );
        if command == "retain-success-cancel-healthy" {
            assert_eq!(text, "Tool execution cancelled.");
        } else if command == "handoff-io-healthy" {
            assert!(text.contains("exec output offload failed"), "{text}");
            assert_eq!(
                fields.as_ref().unwrap()["code"],
                "exec_output_offload_failed"
            );
        } else if matches!(
            command,
            "handoff-io-kill-refused" | "handoff-io-settle-running"
        ) {
            assert!(text.contains("exec output offload failed"), "{text}");
            assert!(
                text.contains("The command in environment `worker-a` was not confirmed to stop."),
                "{text}"
            );
            assert!(text.contains("its outcome is unknown"), "{text}");
            assert!(text.contains("may still be running"), "{text}");
            assert!(!text.contains("Tool execution cancelled."), "{text}");
            assert!(!text.to_lowercase().contains("disconnect"), "{text}");
            assert!(!text.to_lowercase().contains("reconnect"), "{text}");
            assert_ne!(fields.as_ref().unwrap()["code"], "env_offline");
        } else {
            assert!(*remote.disconnect.borrow(), "kill did not observe the loss");
            assert_disconnect_text(text, "worker-a", on_demand);
            assert_eq!(fields.as_ref().unwrap()["code"], "env_offline");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_then_lost_kill() {
        handoff_case("handoff-io-lost", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_then_lost_kill_after_foreground_wait() {
        handoff_case("handoff-io-lost", false, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_healthy_cleanup() {
        handoff_case("handoff-io-healthy", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_after_refused_stop_reports_unknown() {
        handoff_case("handoff-io-kill-refused", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_io_error_after_settle_running_reports_unknown() {
        handoff_case("handoff-io-settle-running", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_lost_kill() {
        handoff_case("retain-success-cancel", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_healthy() {
        handoff_case("retain-success-cancel-healthy", true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_successful_retention_then_interrupted_lost_kill_no_terminal() {
        handoff_case("retain-success-cancel-missing", true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_handoff_lost_kill_reports_unknown_outcome() {
        handoff_case("handoff-close-lost", true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closing_handoff_lost_kill_reports_unknown_outcome_no_terminal() {
        handoff_case("handoff-close-missing", true, false).await;
    }

    async fn shell_background_disconnect(on_demand: bool) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![
            vec![(
                "execute",
                json!({"command": "sleep 30", "title": "Shell background", "runInBackground": true, "env": "worker-a"}),
            )],
            vec![],
        ]);
        let server = launch_server(&home, model, true).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", "worker-a"],
                    "defaultEnv": "local",
                    "toolMode": "shell",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        attach(&mut client, &sid).await;
        if on_demand {
            mark_on_demand(&mut client, &sid, "worker-a").await;
        }
        run_turn(&mut client, &sid, "background shell").await;
        let task_id = started_task(&server, &sid, "sleep 30").await;
        let disposed = tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .expect("remote dispose timed out");
        assert!(disposed.is_ok(), "dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &sid, &task_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        let text = result_text(&ended.result);
        assert_disconnect_text(&text, "worker-a", on_demand);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_demand_shell_background_disconnect_keeps_on_demand_wording() {
        shell_background_disconnect(true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_shell_background_disconnect_keeps_offline_wording() {
        shell_background_disconnect(false).await;
    }

    async fn shell_background_uses_current_on_demand(
        initial: bool,
        current: bool,
        immediate: bool,
    ) {
        let home = Home::new();
        let (model, _) = CapturingScriptedModel::new(vec![]);
        let server = launch_server(&home, model.clone(), true).await;
        let (view, task) = mount_remote(&server, "worker-a", &home.worker_a()).await;
        let mut client = Client::connect(&server).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.local_dir(),
                    "envs": ["local", {"target": "worker-a", "cwd": home.worker_a(), "onDemand": initial}],
                    "defaultEnv": "local",
                    "toolMode": "shell",
                    "permissionPolicy": {"preset": "full-access"}
                }),
            )
            .await;
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned();
        attach(&mut client, &sid).await;
        model.push_turn(vec![
            vec![(
                "execute",
                json!({"command": "export DIM_REVIEW3=alive; printf ready", "env": "worker-a"}),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "open remote shell").await;
        let (failed, text, _) = last_tool_result(&server, &sid).await;
        assert!(!failed && text.contains("ready"), "{text}");
        if initial != current {
            if initial {
                let detached = client
                    .rpc(
                        "session.env.detach",
                        json!({"sessionId": sid, "target": "worker-a"}),
                    )
                    .await;
                assert!(detached.get("error").is_none(), "{detached}");
            }
            let updated = client
                .rpc(
                    "session.env.attach",
                    json!({
                        "sessionId": sid,
                        "target": "worker-a",
                        "cwd": home.worker_a(),
                        "onDemand": current
                    }),
                )
                .await;
            let env = updated["result"]["envs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|env| env["target"] == "worker-a")
                .unwrap();
            assert_eq!(env["onDemand"], current, "{updated}");
            assert_eq!(env["online"], true, "{updated}");
        }
        model.push_turn(vec![
            vec![(
                "execute",
                json!({"command": "printf '%s' \"$DIM_REVIEW3\"", "env": "worker-a"}),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "the shell survived the mark change").await;
        let (failed, text, _) = last_tool_result(&server, &sid).await;
        assert!(
            !failed && text.contains("alive"),
            "the shell was recreated: {text}"
        );
        let command = "mkfifo gate && read value <gate";
        model.push_turn(vec![
            vec![(
                "execute",
                json!({
                    "command": command,
                    "env": "worker-a",
                    "runInBackground": immediate,
                    "timeoutMs": 10
                }),
            )],
            vec![],
        ]);
        run_turn(&mut client, &sid, "run on the existing shell").await;
        let task_id = started_task(&server, &sid, command).await;
        tokio::time::timeout(WAIT_TIMEOUT, view.dispose())
            .await
            .expect("remote dispose timed out")
            .expect("dispose failed");
        let _ = tokio::time::timeout(WAIT_TIMEOUT, task).await;
        wait_exec_ended(&mut client, &task_id).await;
        let ended = ended_data(&server, &sid, &task_id).await;
        server.shutdown();
        server.join().await.unwrap();
        assert_eq!(ended.status, dim_agent_types::ExecStatus::Failed);
        assert_disconnect_text(&result_text(&ended.result), "worker-a", current);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_uses_new_on_demand_after_mark_added() {
        shell_background_uses_current_on_demand(false, true, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_uses_new_offline_after_mark_removed() {
        shell_background_uses_current_on_demand(true, false, true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_background_foreground_uses_new_on_demand() {
        shell_background_uses_current_on_demand(false, true, false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_registered_stop_lost_kill_no_terminal() {
        stop_unload_case("stop-unload-probe-missing").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn handoff_registered_stop_replies_before_second_wait_finishes() {
        stop_unload_case("stop-unload-probe-pending").await;
    }
}
