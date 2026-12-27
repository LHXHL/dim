use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response, Sse, sse::Event},
    routing::{get, post},
};
use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::environment::{
    EnvService, EnvironmentManifest, MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::history::HistoryRenderer;
use dim_agent_capabilities::host::{
    HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream,
};
use dim_agent_capabilities::host_platform::{Os, TaskFailure, WaitReply, WaitStatus};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::ModelRequest;
use dim_app_server::environment::ExecutionEnvironments;
use dim_app_server::mcp::{
    McpError, McpOperations, McpOwner, McpService, McpSession, McpSourceState, McpStateChanged,
    RegisterMcpPlugin, server::McpServerError, session_state_changes,
};
use dim_app_server::{RunningServer, ServerConfig, serve};
use dim_endpoint::{EndpointConfig, serve_channel};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, FiberView, Key};
use rutis_bridge::session::{HostDispatch, Reply, Value as SessionValue, host_key};
use rutis_bridge::{Session, memory};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, broadcast, watch};
use tokio_util::sync::CancellationToken;

const WAIT_TIMEOUT: Duration = Duration::from_secs(15);

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(label: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            PathBuf::from("/tmp").join(format!("dim-mcp-3266-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::create_dir_all(dir.join("plugin")).unwrap();
        std::fs::create_dir_all(dir.join("worker-a")).unwrap();
        std::fs::create_dir_all(dir.join("worker-b")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn plugin(&self) -> PathBuf {
        self.0.join("plugin")
    }

    fn worker_a(&self) -> PathBuf {
        self.0.join("worker-a")
    }

    fn worker_b(&self) -> PathBuf {
        self.0.join("worker-b")
    }

    fn socket(&self) -> PathBuf {
        self.0.join("s.sock")
    }

    fn root(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RpcClient {
    stream: BufReader<UnixStream>,
    id: u64,
}

impl RpcClient {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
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
        let id = self.id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut encoded = serde_json::to_string(&request).unwrap();
        encoded.push('\n');
        self.stream
            .get_mut()
            .write_all(encoded.as_bytes())
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            let mut line = String::new();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for {method}");
            let bytes = tokio::time::timeout(remaining, self.stream.read_line(&mut line))
                .await
                .expect("rpc read timeout")
                .unwrap();
            assert!(bytes > 0, "server closed connection during {method}");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let response = self.rpc(method, params).await;
        assert!(
            response.get("error").is_none(),
            "{method} returned error: {response}"
        );
        response["result"].clone()
    }

    async fn wait_mcp_state(&mut self, session_id: &str, server_id: &str, expected: &str) -> Value {
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            let state = self
                .ok("session.mcp", json!({"sessionId": session_id}))
                .await;
            if let Some(entry) = state["servers"]
                .as_array()
                .and_then(|servers| servers.iter().find(|item| item["id"] == server_id))
                && entry["state"] == expected
            {
                return entry.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {server_id} == {expected}; last state: {state}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

struct RemoteHttpMcp {
    calls: AtomicUsize,
    sse_events: broadcast::Sender<(String, String)>,
}

impl RemoteHttpMcp {
    async fn start() -> (
        Arc<Self>,
        String,
        String,
        CancellationToken,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let state = Arc::new(Self {
            calls: AtomicUsize::new(0),
            sse_events: broadcast::channel(32).0,
        });
        async fn http_rpc(
            State(state): State<Arc<RemoteHttpMcp>>,
            Json(body): Json<Value>,
        ) -> Response {
            let Some(id) = body.get("id").cloned() else {
                return StatusCode::ACCEPTED.into_response();
            };
            let result = match body["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "http-fixture", "version": "1"}
                }),
                "tools/list" => json!({
                    "tools": [{
                        "name": "http_ping",
                        "description": "Ping over HTTP",
                        "inputSchema": {"type": "object", "properties": {}}
                    }]
                }),
                "tools/call" => {
                    state.calls.fetch_add(1, Ordering::SeqCst);
                    json!({"content": [{"type": "text", "text": "http-pong"}]})
                }
                other => panic!("unexpected HTTP MCP method: {other}"),
            };
            let mut response =
                Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response();
            response
                .headers_mut()
                .insert("mcp-session-id", "http-s1".parse().unwrap());
            response
        }
        async fn http_events() -> Sse<futures_util::stream::Pending<Result<Event, Infallible>>> {
            Sse::new(futures_util::stream::pending())
        }
        async fn http_delete() -> StatusCode {
            StatusCode::NO_CONTENT
        }
        async fn sse_stream(State(state): State<Arc<RemoteHttpMcp>>) -> impl IntoResponse {
            let rx = state.sse_events.subscribe();
            let initial = futures_util::stream::once(async {
                Ok::<_, Infallible>(Event::default().event("endpoint").data("/sse/messages"))
            });
            let messages = futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.ok().map(|(event, data)| {
                    (
                        Ok::<_, Infallible>(Event::default().event(event).data(data)),
                        rx,
                    )
                })
            });
            Sse::new(futures_util::stream::StreamExt::chain(initial, messages))
        }
        async fn sse_post(
            State(state): State<Arc<RemoteHttpMcp>>,
            Json(body): Json<Value>,
        ) -> StatusCode {
            let Some(id) = body.get("id").cloned() else {
                return StatusCode::ACCEPTED;
            };
            let result = match body["method"].as_str().unwrap_or_default() {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "sse-fixture", "version": "1"}
                }),
                "tools/list" => json!({
                    "tools": [{
                        "name": "sse_ping",
                        "description": "Ping over SSE",
                        "inputSchema": {"type": "object", "properties": {}}
                    }]
                }),
                "tools/call" => {
                    state.calls.fetch_add(1, Ordering::SeqCst);
                    json!({"content": [{"type": "text", "text": "sse-pong"}]})
                }
                other => panic!("unexpected SSE MCP method: {other}"),
            };
            let payload = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
            let _ = state.sse_events.send(("message".to_owned(), payload));
            StatusCode::ACCEPTED
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let router = Router::new()
            .route("/mcp", post(http_rpc).get(http_events).delete(http_delete))
            .route("/sse", get(sse_stream))
            .route("/sse/messages", post(sse_post))
            .with_state(state.clone());
        let task = tokio::spawn(
            axum::serve(listener, router)
                .with_graceful_shutdown(stop.clone().cancelled_owned())
                .into_future(),
        );
        (
            state,
            format!("http://{addr}/mcp"),
            format!("http://{addr}/sse"),
            stop,
            task,
        )
    }
}

fn write_stdio_fixture_script(dir: &Path) -> PathBuf {
    let script = dir.join("stdio-mcp-fixture.cjs");
    let source = r#"
const fs = require('node:fs');
const readline = require('node:readline');

const marker = process.env.MCP_MARKER_FILE;
if (marker) {
  fs.writeFileSync(marker, JSON.stringify({
    pid: process.pid,
    cwd: process.cwd(),
    label: process.env.MCP_LABEL || '',
  }));
}

const rl = readline.createInterface({ input: process.stdin });
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n');

rl.on('line', (line) => {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  if (message.id === undefined) {
    return;
  }
  if (message.method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id: message.id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: {} },
        serverInfo: { name: 'stdio-target-fixture', version: '1' },
      },
    });
  } else if (message.method === 'tools/list') {
    send({
      jsonrpc: '2.0',
      id: message.id,
      result: {
        tools: [{
          name: 'whoami',
          description: 'Report spawned process cwd and pid',
          inputSchema: { type: 'object', properties: {} },
        }],
      },
    });
  } else if (message.method === 'tools/call') {
    send({
      jsonrpc: '2.0',
      id: message.id,
      result: {
        content: [{
          type: 'text',
          text: JSON.stringify({
            pid: process.pid,
            cwd: process.cwd(),
            label: process.env.MCP_LABEL || '',
          }),
        }],
      },
    });
  } else if (message.method === 'ping') {
    send({ jsonrpc: '2.0', id: message.id, result: {} });
  } else {
    send({
      jsonrpc: '2.0',
      id: message.id,
      error: { code: -32601, message: 'unknown method' },
    });
  }
});
"#;
    std::fs::write(&script, source).unwrap();
    script
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: kill with signal 0 only probes process existence without signaling it.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn wait_process_dead(pid: i32) {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while process_alive(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "remote stdio MCP process {pid} did not terminate cleanly"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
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
            changed = states.changed() => changed.expect("watch closed"),
            _ = tokio::time::sleep(remaining) => panic!("timed out waiting for fiber"),
        }
    }
}

async fn mount_remote_endpoint(
    server: &RunningServer,
    name: &str,
    root_dir: &Path,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let (kernel_ch, remote_ch) = memory::pair();
    let config = EndpointConfig::remote(
        name,
        vec![root_dir.to_path_buf()],
        Some(root_dir.to_path_buf()),
    )
    .expect("valid endpoint config");
    let task = tokio::spawn(async move {
        serve_channel(config, remote_ch)
            .await
            .expect("remote endpoint exits cleanly");
    });
    let session = server.root().plugin(Session::new(kernel_ch));
    wait_fiber_active(&session).await;
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");
    let target = MountTarget::remote(name).unwrap();
    envs.wait_target(
        &target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote target mounted");
    (session, task)
}

struct StaticModel;

impl ModelDriver for StaticModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let chunks = vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "done".into(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id: "done".into(),
                    reason: ModelStopReason::EndTurn,
                }),
            ];
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

async fn start_server(ws: &TempWorkspace, disable_local_stdio: bool) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.startup_timeout(Duration::from_secs(30));
    dim_agent_capabilities::defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig {
            boundary: None,
            output_root: ws.home().join("outputs"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_agent_capabilities::defaults::mock_model_hosts_with_model(
        &mut builder,
        HistoryRenderer::default(),
        Arc::new(StaticModel),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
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
    let config = ServerConfig {
        unix_path: Some(ws.socket()),
        websocket_address: None,
        target_home: Some(ws.home()),
        platform_home: Some(ws.home()),
        file_roots: vec![ws.project()],
        model_catalog: Some(Arc::new(models)),
        mcp_disable_local_stdio: disable_local_stdio,
        startup_timeout: Duration::from_secs(30),
        ..ServerConfig::default()
    };
    serve(builder, config).await.expect("start app server")
}

#[tokio::test]
async fn disable_local_stdio_blocks_all_five_paths_while_remote_http_and_sse_work() {
    let ws = TempWorkspace::new("policy");
    let script = write_stdio_fixture_script(ws.root());
    let marker_user = ws.root().join("spawned-user.json");
    let marker_user_explicit = ws.root().join("spawned-user-explicit.json");
    let marker_user_session_default = ws.root().join("spawned-user-session-default.json");
    let marker_project = ws.root().join("spawned-project.json");
    let marker_plugin = ws.root().join("spawned-plugin.json");
    let marker_plugin_rt = ws.root().join("spawned-plugin-rt.json");
    let marker_probe = ws.root().join("spawned-probe.json");
    let marker_temp = ws.root().join("spawned-temp.json");

    let (_http_state, http_url, sse_url, http_stop, http_task) = RemoteHttpMcp::start().await;

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "user-stdio": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "env": { "MCP_MARKER_FILE": &marker_user }
                },
                "user-stdio-explicit": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "local",
                    "env": { "MCP_MARKER_FILE": &marker_user_explicit }
                },
                "user-stdio-session-default": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "session_default",
                    "env": { "MCP_MARKER_FILE": &marker_user_session_default }
                },
                "user-http": {
                    "type": "http",
                    "url": &http_url
                },
                "user-sse": {
                    "type": "sse",
                    "url": &sse_url
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(
        ws.project().join(".mcp.json"),
        json!({
            "mcpServers": {
                "proj-stdio": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "env": { "MCP_MARKER_FILE": &marker_project }
                },
                "proj-http": {
                    "type": "http",
                    "url": &http_url
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let mut client = RpcClient::connect(&server).await;

    let mcp_service = server.service::<McpService>().expect("McpService");
    mcp_service
        .register(RegisterMcpPlugin {
            plugin: "plug".into(),
            dir: ws.plugin().to_string_lossy().into_owned(),
            document: json!({
                "mcpServers": {
                    "stdio": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "env": { "MCP_MARKER_FILE": &marker_plugin }
                    },
                    "http": {
                        "type": "http",
                        "url": &http_url
                    }
                }
            }),
        })
        .await
        .expect("register plugin MCP");

    let rt_ctx = Ctx::root().unwrap();
    mcp_service
        .register_runtime(
            &rt_ctx,
            RegisterMcpPlugin {
                plugin: "rtplug".into(),
                dir: ws.plugin().to_string_lossy().into_owned(),
                document: json!({
                    "mcpServers": {
                        "stdio": {
                            "type": "stdio",
                            "command": "node",
                            "args": [&script],
                            "env": { "MCP_MARKER_FILE": &marker_plugin_rt }
                        }
                    }
                }),
            },
        )
        .await
        .expect("register runtime plugin MCP");

    let catalog = client.ok("mcp.catalog", json!({"cwd": ws.project()})).await;
    let project_rev = catalog["projectRevision"].as_str().unwrap().to_owned();
    let _ = client
        .ok(
            "mcp.set_enabled",
            json!({
                "cwd": ws.project(),
                "id": "proj-stdio",
                "source": "project",
                "expectedVersion": project_rev,
                "enabled": true,
            }),
        )
        .await;
    let catalog = client.ok("mcp.catalog", json!({"cwd": ws.project()})).await;
    let project_rev = catalog["projectRevision"].as_str().unwrap().to_owned();
    let _ = client
        .ok(
            "mcp.set_enabled",
            json!({
                "cwd": ws.project(),
                "id": "proj-http",
                "source": "project",
                "expectedVersion": project_rev,
                "enabled": true,
            }),
        )
        .await;

    let session = client
        .ok(
            "session.create",
            json!({"cwd": ws.project().to_string_lossy()}),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    for blocked in [
        "user-stdio",
        "user-stdio-explicit",
        "user-stdio-session-default",
        "proj-stdio",
        "plug:stdio",
        "rtplug:stdio",
    ] {
        let state = client.wait_mcp_state(&session_id, blocked, "failed").await;
        let message = state["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("host-local stdio MCP servers are disabled by server policy"),
            "{blocked}: {state}"
        );
    }

    for allowed in ["user-http", "user-sse", "proj-http", "plug:http"] {
        let state = client.wait_mcp_state(&session_id, allowed, "ready").await;
        assert_eq!(state["state"], "ready", "{allowed}: {state}");
    }

    let ops = server
        .root()
        .get_at::<McpOperations>(&dim_app_server::mcp::management_key())
        .expect("McpOperations");
    let loader = server.root().get::<rutis_loader::Loader>().expect("Loader");
    let owner = McpOwner::new(
        server.root().clone(),
        (*loader).clone(),
        Duration::from_secs(5),
    );
    let project_root = ops.project_root(&ws.project());
    let cancel = CancellationToken::new();
    for id in [
        "user-stdio",
        "user-stdio-explicit",
        "proj-stdio",
        "plug:stdio",
        "rtplug:stdio",
    ] {
        let err = ops
            .server(owner.clone(), project_root, id.into(), &cancel)
            .await
            .err()
            .expect("local stdio acquisition must fail");
        assert!(
            matches!(err, McpError::Server(McpServerError::LocalStdioDisabled)),
            "{id} returned {err:?}"
        );
    }

    for probe_params in [
        json!({"source": "user", "id": "user-stdio"}),
        json!({"source": "project", "id": "proj-stdio", "cwd": ws.project()}),
        json!({"source": "plugin", "id": "plug:stdio"}),
        json!({
            "source": "user",
            "id": "adhoc",
            "configuration": {
                "type": "stdio",
                "command": "node",
                "args": [&script],
                "env": { "MCP_MARKER_FILE": &marker_probe }
            }
        }),
    ] {
        let refused = client.rpc("mcp.test", probe_params.clone()).await;
        assert_eq!(
            refused["error"]["data"]["appError"], "mcp_local_stdio_disabled",
            "probe must fail with policy error for {probe_params}: {refused}"
        );
    }

    for probe_ok in [
        json!({"source": "user", "id": "user-http"}),
        json!({"source": "user", "id": "user-sse"}),
    ] {
        let tested = client.ok("mcp.test", probe_ok.clone()).await;
        assert_eq!(tested["status"], "connected", "{probe_ok}: {tested}");
    }

    for temp_entry in [
        json!({
            "type": "stdio",
            "command": "node",
            "args": [&script],
            "env": { "MCP_MARKER_FILE": &marker_temp }
        }),
        json!({
            "type": "stdio",
            "command": "node",
            "args": [&script],
            "target": "local",
            "env": { "MCP_MARKER_FILE": &marker_temp }
        }),
        json!({
            "type": "stdio",
            "command": "node",
            "args": [&script],
            "target": "session_default",
            "env": { "MCP_MARKER_FILE": &marker_temp }
        }),
    ] {
        let refused = client
            .rpc(
                "session.mcp_temporary.attach",
                json!({
                    "sessionId": session_id,
                    "bindingId": uuid::Uuid::new_v4(),
                    "servers": { "local-temp": temp_entry }
                }),
            )
            .await;
        assert_eq!(
            refused["error"]["data"]["appError"], "mcp_local_stdio_disabled",
            "temporary local stdio must fail with policy error: {refused}"
        );
    }

    let http_binding = uuid::Uuid::new_v4();
    let _ = client
        .ok(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": http_binding,
                "servers": {
                    "temp-http": {
                        "type": "http",
                        "url": &http_url
                    }
                }
            }),
        )
        .await;
    let _ = client
        .ok(
            "session.mcp_temporary.detach",
            json!({
                "sessionId": session_id,
                "bindingId": http_binding,
            }),
        )
        .await;

    for marker in [
        &marker_user,
        &marker_user_explicit,
        &marker_user_session_default,
        &marker_project,
        &marker_plugin,
        &marker_plugin_rt,
        &marker_probe,
        &marker_temp,
    ] {
        assert!(
            !marker.exists(),
            "no local stdio process may spawn when disabled: {}",
            marker.display()
        );
    }

    let _ = client
        .ok("session.close", json!({"sessionId": session_id}))
        .await;
    let _ = rt_ctx.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
    http_stop.cancel();
    let _ = http_task.await;
}

#[tokio::test]
async fn target_routed_stdio_spawns_on_remote_enforces_allowed_envs_and_cleans_up() {
    let ws = TempWorkspace::new("target-routing");
    let script = write_stdio_fixture_script(ws.root());
    let marker_a = ws.worker_a().join("remote-a.json");
    let marker_b = ws.worker_b().join("remote-b.json");
    let marker_disallowed = ws.root().join("disallowed.json");
    let marker_offline = ws.root().join("offline.json");
    let marker_probe = ws.worker_a().join("probe-a.json");
    let marker_temp_a = ws.worker_a().join("temp-a.json");
    let marker_temp_disallowed = ws.root().join("temp-disallowed.json");
    let marker_temp_offline = ws.root().join("temp-offline.json");
    let marker_default = ws.root().join("default-target.json");

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "on-worker-a": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-a",
                    "env": {
                        "MCP_MARKER_FILE": &marker_a,
                        "MCP_LABEL": "worker-a"
                    }
                },
                "on-disallowed": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-b",
                    "env": {
                        "MCP_MARKER_FILE": &marker_disallowed,
                        "MCP_LABEL": "disallowed"
                    }
                },
                "on-offline": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-offline",
                    "env": {
                        "MCP_MARKER_FILE": &marker_offline,
                        "MCP_LABEL": "offline"
                    }
                },
                "on-session-default": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "session_default",
                    "env": {
                        "MCP_MARKER_FILE": &marker_default,
                        "MCP_LABEL": "session-default"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let (ep_a, task_a) = mount_remote_endpoint(&server, "worker-a", &ws.worker_a()).await;
    let (ep_b, task_b) = mount_remote_endpoint(&server, "worker-b", &ws.worker_b()).await;

    let mut client = RpcClient::connect(&server).await;

    let probe_ok = client
        .ok(
            "mcp.test",
            json!({
                "source": "user",
                "id": "probe-remote",
                "configuration": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-a",
                    "env": {
                        "MCP_MARKER_FILE": &marker_probe,
                        "MCP_LABEL": "probe-a"
                    }
                }
            }),
        )
        .await;
    assert_eq!(probe_ok["status"], "connected", "{probe_ok}");
    assert_eq!(probe_ok["tools"][0]["name"], "whoami");
    let probe_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_probe).unwrap()).unwrap();
    assert_eq!(
        PathBuf::from(probe_info["cwd"].as_str().unwrap()),
        ws.worker_a()
    );
    wait_process_dead(probe_info["pid"].as_i64().unwrap() as i32).await;

    let probe_offline = client
        .rpc(
            "mcp.test",
            json!({
                "source": "user",
                "id": "probe-offline",
                "configuration": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-offline"
                }
            }),
        )
        .await;
    assert_eq!(
        probe_offline["error"]["data"]["appError"], "mcp_target_offline",
        "{probe_offline}"
    );

    let probe_var_cwd = client
        .rpc(
            "mcp.test",
            json!({
                "source": "user",
                "id": "probe-var-cwd",
                "configuration": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-a",
                    "cwd": "${HOME}/mcp"
                }
            }),
        )
        .await;
    assert_eq!(
        probe_var_cwd["result"]["status"], "failed",
        "{probe_var_cwd}"
    );
    assert!(
        probe_var_cwd["result"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("${VAR}"),
        "{probe_var_cwd}"
    );

    let late_dir = ws.root().join("worker-offline");
    std::fs::create_dir_all(&late_dir).unwrap();
    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-a", "cwd": ws.worker_a().to_string_lossy() },
                    { "target": "worker-offline", "cwd": late_dir.to_string_lossy() }
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    let state_a = client
        .wait_mcp_state(&session_id, "on-worker-a", "ready")
        .await;
    assert_eq!(state_a["state"], "ready");
    let info_a: Value = serde_json::from_str(&std::fs::read_to_string(&marker_a).unwrap()).unwrap();
    assert_eq!(
        PathBuf::from(info_a["cwd"].as_str().unwrap()),
        ws.worker_a()
    );
    let pid_a = info_a["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(pid_a));

    let live_session = server
        .agent()
        .expect("agent")
        .get_session(&session_id)
        .expect("live session");
    let mcp_session = live_session
        .session_service::<McpSession>()
        .expect("McpSession");
    let tool_reply = mcp_session
        .call("on-worker-a".into(), "whoami".into(), Default::default())
        .await
        .expect("call remote stdio MCP tool");
    let reply_text = match tool_reply.content {
        dim_agent_types::ToolContent::Blocks(blocks) => match blocks.first() {
            Some(dim_agent_types::ToolContentBlock::Text { text }) => text.clone(),
            other => panic!("unexpected tool reply blocks: {other:?}"),
        },
        dim_agent_types::ToolContent::Text(text) => text,
    };
    let reply_json: Value = serde_json::from_str(&reply_text).unwrap();
    assert_eq!(reply_json["pid"].as_i64().unwrap() as i32, pid_a);
    assert_eq!(
        PathBuf::from(reply_json["cwd"].as_str().unwrap()),
        ws.worker_a()
    );
    assert_eq!(reply_json["label"], "worker-a");

    let state_default = client
        .wait_mcp_state(&session_id, "on-session-default", "ready")
        .await;
    assert_eq!(state_default["state"], "ready");
    let info_default: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_default).unwrap()).unwrap();
    assert_eq!(
        PathBuf::from(info_default["cwd"].as_str().unwrap()),
        ws.worker_a()
    );
    let pid_default_a = info_default["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(pid_default_a));

    let state_disallowed = client
        .wait_mcp_state(&session_id, "on-disallowed", "failed")
        .await;
    assert!(
        state_disallowed["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not allowed"),
        "{state_disallowed}"
    );
    assert!(
        !marker_disallowed.exists(),
        "disallowed target must not fall back to local or spawn on remote"
    );

    let state_offline = client
        .wait_mcp_state(&session_id, "on-offline", "failed")
        .await;
    assert!(
        state_offline["message"]
            .as_str()
            .unwrap_or_default()
            .contains("offline"),
        "{state_offline}"
    );
    assert!(
        !marker_offline.exists(),
        "offline target must not fall back to local"
    );

    let temp_disallowed = client
        .rpc(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": uuid::Uuid::new_v4(),
                "servers": {
                    "bad": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-b",
                        "env": { "MCP_MARKER_FILE": &marker_temp_disallowed }
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        temp_disallowed["error"]["data"]["appError"], "mcp_target_not_allowed",
        "{temp_disallowed}"
    );
    assert!(!marker_temp_disallowed.exists());

    let temp_offline = client
        .rpc(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": uuid::Uuid::new_v4(),
                "servers": {
                    "off": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-offline",
                        "env": { "MCP_MARKER_FILE": &marker_temp_offline }
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        temp_offline["error"]["data"]["appError"], "mcp_target_offline",
        "{temp_offline}"
    );
    assert!(!marker_temp_offline.exists());

    let temp_binding = uuid::Uuid::new_v4();
    let _ = client
        .ok(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": temp_binding,
                "servers": {
                    "remote-temp": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-a",
                        "env": { "MCP_MARKER_FILE": &marker_temp_a }
                    }
                }
            }),
        )
        .await;
    let temp_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_temp_a).unwrap()).unwrap();
    assert_eq!(
        PathBuf::from(temp_info["cwd"].as_str().unwrap()),
        ws.worker_a()
    );
    let temp_pid = temp_info["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(temp_pid));

    let _ = client
        .ok(
            "session.mcp_temporary.detach",
            json!({
                "sessionId": session_id,
                "bindingId": temp_binding
            }),
        )
        .await;
    wait_process_dead(temp_pid).await;

    let marker_temp_detach = ws.worker_a().join("temp-detach.json");
    let temp_detach_binding = uuid::Uuid::new_v4();
    let _ = client
        .ok(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": temp_detach_binding,
                "servers": {
                    "remote-temp-detach": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-a",
                        "env": { "MCP_MARKER_FILE": &marker_temp_detach }
                    }
                }
            }),
        )
        .await;
    let temp_detach_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_temp_detach).unwrap()).unwrap();
    let temp_detach_pid = temp_detach_info["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(temp_detach_pid));

    let _ = client
        .ok(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "cwd": ws.worker_b().to_string_lossy(),
                "makeDefault": true
            }),
        )
        .await;
    wait_process_dead(pid_default_a).await;
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    let pid_default_b = loop {
        if let Ok(raw) = std::fs::read_to_string(&marker_default)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val["cwd"].as_str() == Some(ws.worker_b().to_str().unwrap())
        {
            break val["pid"].as_i64().unwrap() as i32;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session_default did not re-spawn on worker-b"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(process_alive(pid_default_b));

    let _ = client
        .ok(
            "session.env.detach",
            json!({
                "sessionId": session_id,
                "target": "worker-a"
            }),
        )
        .await;
    wait_process_dead(pid_a).await;
    wait_process_dead(temp_detach_pid).await;
    let state_a_after_detach = client
        .wait_mcp_state(&session_id, "on-worker-a", "failed")
        .await;
    assert!(
        state_a_after_detach["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not allowed"),
        "{state_a_after_detach}"
    );

    let (ep_late, task_late) = mount_remote_endpoint(&server, "worker-offline", &late_dir).await;
    let state_late_ready = client
        .wait_mcp_state(&session_id, "on-offline", "ready")
        .await;
    assert_eq!(state_late_ready["state"], "ready");
    let late_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_offline).unwrap()).unwrap();
    let late_pid = late_info["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(late_pid));
    ep_late.dispose().await.unwrap();
    task_late.await.unwrap();
    wait_process_dead(late_pid).await;

    let _ = client
        .ok("session.close", json!({"sessionId": session_id}))
        .await;
    wait_process_dead(pid_default_b).await;

    let cfg = client
        .ok(
            "mcp.configuration",
            json!({"source": "user", "id": "on-worker-a"}),
        )
        .await;
    assert_eq!(cfg["configuration"]["target"], "worker-a");
    let rev = cfg["revision"].as_str().unwrap().to_owned();
    let _ = client
        .ok(
            "mcp.update",
            json!({
                "source": "user",
                "id": "on-worker-a",
                "expectedVersion": rev,
                "patch": {"target": "session_default"}
            }),
        )
        .await;
    let cfg = client
        .ok(
            "mcp.configuration",
            json!({"source": "user", "id": "on-worker-a"}),
        )
        .await;
    assert_eq!(cfg["configuration"]["target"], "session_default");
    let rev = cfg["revision"].as_str().unwrap().to_owned();
    let _ = client
        .ok(
            "mcp.update",
            json!({
                "source": "user",
                "id": "on-worker-a",
                "expectedVersion": rev,
                "patch": {"target": null}
            }),
        )
        .await;
    let cfg = client
        .ok(
            "mcp.configuration",
            json!({"source": "user", "id": "on-worker-a"}),
        )
        .await;
    assert!(cfg["configuration"].get("target").is_none(), "{cfg}");

    let session2 = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-b", "cwd": ws.worker_b().to_string_lossy() }
                ],
                "defaultEnv": "worker-b"
            }),
        )
        .await;
    let session2_id = session2["sessionId"].as_str().unwrap().to_owned();
    let _ = client
        .wait_mcp_state(&session2_id, "on-disallowed", "ready")
        .await;
    let info_b: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_disallowed).unwrap()).unwrap();
    let pid_b = info_b["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(pid_b));
    let _ = marker_b;

    ep_b.dispose().await.unwrap();
    task_b.await.unwrap();
    wait_process_dead(pid_b).await;
    let state_b_offline = client
        .wait_mcp_state(&session2_id, "on-disallowed", "failed")
        .await;
    assert!(
        state_b_offline["message"]
            .as_str()
            .unwrap_or_default()
            .contains("offline"),
        "{state_b_offline}"
    );

    let _ = client
        .ok("session.close", json!({"sessionId": session2_id}))
        .await;
    ep_a.dispose().await.unwrap();
    task_a.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn untargeted_stdio_does_not_fall_back_to_local_when_local_is_detached_from_session() {
    let ws = TempWorkspace::new("no-local-fallback");
    let script = write_stdio_fixture_script(ws.root());
    let marker_local = ws.root().join("local-should-not-spawn.json");
    let marker_remote = ws.worker_a().join("remote-ok.json");

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "implicit-local": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "env": { "MCP_MARKER_FILE": &marker_local }
                },
                "remote-a": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-a",
                    "env": { "MCP_MARKER_FILE": &marker_remote }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, false).await;
    let (ep_a, task_a) = mount_remote_endpoint(&server, "worker-a", &ws.worker_a()).await;
    let mut client = RpcClient::connect(&server).await;

    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-a", "cwd": ws.worker_a().to_string_lossy() }
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    let remote_state = client
        .wait_mcp_state(&session_id, "remote-a", "ready")
        .await;
    assert_eq!(remote_state["state"], "ready");
    let info_remote: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_remote).unwrap()).unwrap();
    let remote_pid = info_remote["pid"].as_i64().unwrap() as i32;

    let local_state = client
        .wait_mcp_state(&session_id, "implicit-local", "failed")
        .await;
    assert!(
        local_state["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not allowed"),
        "{local_state}"
    );
    assert!(!marker_local.exists());

    let _ = client
        .ok("session.close", json!({"sessionId": session_id}))
        .await;
    wait_process_dead(remote_pid).await;
    ep_a.dispose().await.unwrap();
    task_a.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn cli_flag_enforces_mcp_disable_local_stdio_end_to_end() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .arg("--help")
        .output()
        .expect("run dim-app-server --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--mcp-disable-local-stdio"),
        "expected --mcp-disable-local-stdio in --help output: {stdout}"
    );

    let ws = TempWorkspace::new("cli-flag");
    let script = write_stdio_fixture_script(ws.root());
    let marker = ws.root().join("cli-should-not-spawn.json");
    let model_config = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dim-agent-aimux/examples/offline.json");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .arg("--model-config")
        .arg(model_config)
        .arg("--mcp-disable-local-stdio")
        .arg("--unix")
        .arg(ws.socket())
        .arg("--no-ws")
        .arg("--home")
        .arg(ws.home())
        .arg("--platform-home")
        .arg(ws.home())
        .arg("--root")
        .arg(ws.project())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn dim-app-server with --mcp-disable-local-stdio");

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    let stream = loop {
        match UnixStream::connect(ws.socket()).await {
            Ok(stream) => break stream,
            Err(_) => {
                if let Some(status) = child.try_wait().unwrap() {
                    let output = child.wait_with_output().await.unwrap();
                    panic!(
                        "dim-app-server exited early ({status}): {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for dim-app-server socket"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };

    let mut client = RpcClient {
        stream: BufReader::new(stream),
        id: 0,
    };
    let hello = client
        .rpc(
            "hello",
            json!({"protocolVersion": 4, "clientKind": "other"}),
        )
        .await;
    assert!(hello.get("error").is_none(), "{hello}");

    let refused = client
        .rpc(
            "mcp.test",
            json!({
                "source": "user",
                "id": "cli-local",
                "configuration": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "env": { "MCP_MARKER_FILE": &marker }
                }
            }),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "mcp_local_stdio_disabled",
        "{refused}"
    );
    assert!(!marker.exists());

    let _ = child.kill().await;
    let _ = child.wait().await;
}

struct ProvideDispatchPlugin {
    key: Key<dyn HostDispatch>,
    service: Arc<dyn HostDispatch>,
}

impl DynPlugin for ProvideDispatchPlugin {
    fn name(&self) -> &str {
        "TestProvideDispatch"
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            ctx.provide_at(self.key.clone(), self.service.clone())?;
            Ok(Effect::Done)
        })
    }
}

struct StubFsHost;

impl HostDispatch for StubFsHost {
    fn invoke(&self, method: &str, _args: SessionValue) -> Reply {
        Err(rutis_bridge::session::Error::Remote {
            name: "UnknownMethod".into(),
            message: method.into(),
            graph: None,
        })
    }
}

struct GatedManifestService {
    manifest: EnvironmentManifest,
    gate: Option<watch::Receiver<bool>>,
}

impl HostDispatch for GatedManifestService {
    fn invoke(&self, method: &str, _args: SessionValue) -> Reply {
        if method == "describe" {
            let value = serde_json::to_value(&self.manifest).unwrap();
            return match &self.gate {
                Some(gate) => {
                    let mut gate = gate.clone();
                    Ok(SessionValue::future(async move {
                        let _ = gate.wait_for(|ready| *ready).await;
                        Ok(value.into())
                    }))
                }
                None => Ok(value.into()),
            };
        }
        Err(rutis_bridge::session::Error::Remote {
            name: "UnknownMethod".into(),
            message: method.into(),
            graph: None,
        })
    }
}

struct CountingPlatformProxy {
    inner: Arc<dyn HostDispatch>,
    spawn_calls: Arc<AtomicUsize>,
}

impl HostDispatch for CountingPlatformProxy {
    fn invoke(&self, method: &str, args: SessionValue) -> Reply {
        if method == "spawn" {
            self.spawn_calls.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.invoke(method, args)
    }
}

struct StalledHostPlatform {
    info_called: Arc<Notify>,
    spawn_called: Arc<Notify>,
    cleanup_called: Arc<Notify>,
}

impl HostDispatch for StalledHostPlatform {
    fn invoke(&self, method: &str, _args: SessionValue) -> Reply {
        match method {
            "info" => {
                self.info_called.notify_waiters();
                Ok(SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >()))
            }
            "spawn" => {
                self.spawn_called.notify_waiters();
                Ok(SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >()))
            }
            "closeStdin" | "kill" | "settle" => {
                self.cleanup_called.notify_waiters();
                Ok(json!({}).into())
            }
            "wait" => Ok(json!({"status": "exited", "exitCode": 0}).into()),
            other => Err(rutis_bridge::session::Error::Remote {
                name: "UnknownMethod".into(),
                message: other.into(),
                graph: None,
            }),
        }
    }
}

#[tokio::test]
async fn stalled_remote_info_and_spawn_cancel_promptly_on_session_close() {
    let ws = TempWorkspace::new("stalled-remote");
    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "stalled-info": {
                    "type": "stdio",
                    "command": "node",
                    "args": ["-e", ""],
                    "target": "worker-stalled",
                    "cwd": "~"
                },
                "stalled-spawn": {
                    "type": "stdio",
                    "command": "node",
                    "args": ["-e", ""],
                    "target": "worker-stalled",
                    "cwd": ws.worker_a().to_string_lossy()
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let info_called = Arc::new(Notify::new());
    let spawn_called = Arc::new(Notify::new());
    let cleanup_called = Arc::new(Notify::new());
    let info_wait = info_called.notified();
    let spawn_wait = spawn_called.notified();
    let cleanup_wait = cleanup_called.notified();
    tokio::pin!(info_wait);
    tokio::pin!(spawn_wait);
    tokio::pin!(cleanup_wait);
    info_wait.as_mut().enable();
    spawn_wait.as_mut().enable();
    cleanup_wait.as_mut().enable();

    let target = MountTarget::remote("worker-stalled").unwrap();
    let platform: Arc<dyn HostDispatch> = Arc::new(StalledHostPlatform {
        info_called: info_called.clone(),
        spawn_called: spawn_called.clone(),
        cleanup_called: cleanup_called.clone(),
    });
    let manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
        manifest: EnvironmentManifest {
            target: "worker-stalled".into(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.into(),
            home: ws.worker_a().to_string_lossy().into_owned(),
            roots: vec![ws.worker_a().to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
        gate: None,
    });
    let fs_host: Arc<dyn HostDispatch> = Arc::new(StubFsHost);
    let root = server.root();
    root.provide_at(
        host_key(&target.service_name(SERVICE_HOST_PLATFORM)),
        platform,
    )
    .expect("provide stalled remote hostPlatform");
    root.provide_at(
        host_key(&target.service_name(SERVICE_FILE_STORAGE)),
        fs_host,
    )
    .expect("provide stalled remote fileStorage");
    root.provide_at(host_key(&target.manifest_name()), manifest)
        .expect("provide stalled remote manifest");
    server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments")
        .wait_target(
            &target,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("stalled target ready");

    let mut client = RpcClient::connect(&server).await;
    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-stalled", "cwd": ws.worker_a().to_string_lossy() }
                ],
                "defaultEnv": "worker-stalled"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();
    let env_view = client
        .ok("session.env.get", json!({"sessionId": session_id}))
        .await;
    assert_eq!(env_view["envs"][0]["online"], true, "{env_view}");

    tokio::time::timeout(WAIT_TIMEOUT, async {
        tokio::join!(info_wait, spawn_wait);
    })
    .await
    .expect("both stalled info and spawn RPCs should be entered");

    tokio::time::timeout(
        Duration::from_secs(5),
        client.ok("session.close", json!({"sessionId": session_id})),
    )
    .await
    .expect("session.close must not hang on stalled remote info/spawn");

    tokio::time::timeout(Duration::from_secs(5), cleanup_wait)
        .await
        .expect("cancelled remote spawn should trigger best-effort task cleanup");

    server.shutdown();
    tokio::time::timeout(Duration::from_secs(5), server.join())
        .await
        .expect("server shutdown must not hang")
        .unwrap();
}

#[tokio::test]
async fn unready_remote_target_waits_for_readiness_and_retires_on_loss() {
    let ws = TempWorkspace::new("pending-readiness");
    let script = write_stdio_fixture_script(ws.root());
    let marker_saved = ws.worker_a().join("pending-saved.json");
    let marker_temp = ws.worker_a().join("pending-temp.json");
    let (_http_state, http_url, _sse_url, http_stop, http_task) = RemoteHttpMcp::start().await;

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "pending-mcp": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-pending",
                    "cwd": ws.worker_a().to_string_lossy(),
                    "env": {
                        "MCP_MARKER_FILE": &marker_saved,
                        "MCP_LABEL": "pending"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        ws.project().join(".mcp.json"),
        json!({
            "mcpServers": {
                "late-local-project": {
                    "type": "http",
                    "url": &http_url
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let (ep_backing, task_backing) =
        mount_remote_endpoint(&server, "worker-backing", &ws.worker_a()).await;
    let backing_target = MountTarget::remote("worker-backing").unwrap();
    let backing_dispatch = server
        .root()
        .get_at::<dyn HostDispatch>(&host_key(
            &backing_target.service_name(SERVICE_HOST_PLATFORM),
        ))
        .expect("backing hostPlatform");

    let pending_target = MountTarget::remote("worker-pending").unwrap();
    let spawn_calls = Arc::new(AtomicUsize::new(0));
    let (release_ready, ready_rx) = watch::channel(false);
    let proxy: Arc<dyn HostDispatch> = Arc::new(CountingPlatformProxy {
        inner: backing_dispatch,
        spawn_calls: spawn_calls.clone(),
    });
    let gated_manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
        manifest: EnvironmentManifest {
            target: "worker-pending".into(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.into(),
            home: ws.worker_a().to_string_lossy().into_owned(),
            roots: vec![ws.worker_a().to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
        gate: Some(ready_rx),
    });
    let fs_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&pending_target.service_name(SERVICE_FILE_STORAGE)),
        service: Arc::new(StubFsHost),
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&fs_view).await;
    let platform_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&pending_target.service_name(SERVICE_HOST_PLATFORM)),
        service: proxy,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&platform_view).await;
    let manifest_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&pending_target.manifest_name()),
        service: gated_manifest,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&manifest_view).await;

    let mut client = RpcClient::connect(&server).await;
    let catalog = client.ok("mcp.catalog", json!({"cwd": ws.project()})).await;
    let project_rev = catalog["projectRevision"].as_str().unwrap().to_owned();
    let _ = client
        .ok(
            "mcp.set_enabled",
            json!({
                "cwd": ws.project(),
                "id": "late-local-project",
                "source": "project",
                "expectedVersion": project_rev,
                "enabled": true,
            }),
        )
        .await;

    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-backing", "cwd": ws.worker_a().to_string_lossy() },
                    { "target": "worker-pending", "cwd": ws.worker_a().to_string_lossy() }
                ],
                "defaultEnv": "worker-backing"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    let env_before = client
        .ok("session.env.get", json!({"sessionId": session_id}))
        .await;
    let pending_env = env_before["envs"]
        .as_array()
        .and_then(|envs| {
            envs.iter()
                .find(|entry| entry["target"] == "worker-pending")
        })
        .expect("worker-pending in session.env.get");
    assert_eq!(pending_env["online"], false, "{env_before}");

    let state_probing = client
        .wait_mcp_state(&session_id, "pending-mcp", "failed")
        .await;
    assert!(
        state_probing["message"]
            .as_str()
            .unwrap_or_default()
            .contains("offline"),
        "{state_probing}"
    );
    let probe_probing = client
        .rpc("mcp.test", json!({"source": "user", "id": "pending-mcp"}))
        .await;
    assert_eq!(
        probe_probing["error"]["data"]["appError"], "mcp_target_offline",
        "{probe_probing}"
    );
    let temp_probing = client
        .rpc(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": uuid::Uuid::new_v4(),
                "servers": {
                    "temp": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-pending",
                        "cwd": ws.worker_a().to_string_lossy(),
                        "env": { "MCP_MARKER_FILE": &marker_temp }
                    }
                }
            }),
        )
        .await;
    assert_eq!(
        temp_probing["error"]["data"]["appError"], "mcp_target_offline",
        "{temp_probing}"
    );
    assert_eq!(
        spawn_calls.load(Ordering::SeqCst),
        0,
        "remote stdio must not invoke spawn while target is unready/probing"
    );
    assert!(!marker_saved.exists());
    assert!(!marker_temp.exists());

    let _ = release_ready.send(true);
    server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments")
        .wait_target(
            &pending_target,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("pending target becomes ready");

    let state_ready = client
        .wait_mcp_state(&session_id, "pending-mcp", "ready")
        .await;
    assert_eq!(state_ready["state"], "ready");
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 1);
    let saved_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_saved).unwrap()).unwrap();
    let saved_pid = saved_info["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(saved_pid));

    let temp_binding = uuid::Uuid::new_v4();
    let _ = client
        .ok(
            "session.mcp_temporary.attach",
            json!({
                "sessionId": session_id,
                "bindingId": temp_binding,
                "servers": {
                    "temp-ready": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": "worker-pending",
                        "cwd": ws.worker_a().to_string_lossy(),
                        "env": { "MCP_MARKER_FILE": &marker_temp }
                    }
                }
            }),
        )
        .await;
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 2);
    let temp_info: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_temp).unwrap()).unwrap();
    let temp_pid = temp_info["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(temp_pid));

    platform_view.dispose().await.unwrap();
    wait_process_dead(saved_pid).await;
    wait_process_dead(temp_pid).await;
    let state_after_loss = client
        .wait_mcp_state(&session_id, "pending-mcp", "failed")
        .await;
    assert!(
        state_after_loss["message"]
            .as_str()
            .unwrap_or_default()
            .contains("offline"),
        "{state_after_loss}"
    );
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    assert!(
        envs.has_service_ready(&pending_target, EnvService::FileStorage),
        "fileStorage stays ready when only hostPlatform is lost"
    );
    assert!(
        !envs.has_service_ready(&pending_target, EnvService::HostPlatform),
        "hostPlatform must be unready after disposal"
    );
    let probe_files_only = client
        .rpc("mcp.test", json!({"source": "user", "id": "pending-mcp"}))
        .await;
    assert_eq!(
        probe_files_only["error"]["data"]["appError"], "mcp_target_offline",
        "{probe_files_only}"
    );

    let _ = client
        .ok(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "local",
                "cwd": ws.project().to_string_lossy(),
                "makeDefault": false
            }),
        )
        .await;
    let project_ready = client
        .wait_mcp_state(&session_id, "late-local-project", "ready")
        .await;
    assert_eq!(project_ready["state"], "ready");

    let _ = client
        .ok("session.close", json!({"sessionId": session_id}))
        .await;
    manifest_view.dispose().await.unwrap();
    fs_view.dispose().await.unwrap();
    ep_backing.dispose().await.unwrap();
    task_backing.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    http_stop.cancel();
    let _ = http_task.await;
}

struct GatedInfoPlatformProxy {
    inner: Arc<dyn HostDispatch>,
    info_reply: Value,
    info_entered: Arc<Notify>,
    release_info: watch::Receiver<bool>,
    spawn_calls: Arc<AtomicUsize>,
}

impl HostDispatch for GatedInfoPlatformProxy {
    fn invoke(&self, method: &str, args: SessionValue) -> Reply {
        if method == "info" {
            self.info_entered.notify_waiters();
            let mut gate = self.release_info.clone();
            let reply = self.info_reply.clone();
            return Ok(SessionValue::future(async move {
                let _ = gate.wait_for(|ready| *ready).await;
                Ok(reply.into())
            }));
        }
        if method == "spawn" {
            self.spawn_calls.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.invoke(method, args)
    }
}

struct StalledTeardownPlatformProxy {
    inner: Arc<dyn HostDispatch>,
    stall_close_stdin: bool,
    stall_kill: bool,
    close_stdin_calls: Arc<AtomicUsize>,
    kill_calls: Arc<AtomicUsize>,
}

impl HostDispatch for StalledTeardownPlatformProxy {
    fn invoke(&self, method: &str, args: SessionValue) -> Reply {
        if method == "closeStdin" {
            self.close_stdin_calls.fetch_add(1, Ordering::SeqCst);
            if self.stall_close_stdin {
                return Ok(SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >()));
            }
        }
        if method == "kill" {
            self.kill_calls.fetch_add(1, Ordering::SeqCst);
            if self.stall_kill {
                return Ok(SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >()));
            }
        }
        self.inner.invoke(method, args)
    }
}

#[tokio::test]
async fn remote_readiness_loss_during_info_blocks_spawn_and_fails_offline() {
    let ws = TempWorkspace::new("info-readiness-race");
    let script = write_stdio_fixture_script(ws.root());
    let marker = ws.worker_a().join("should-not-spawn.json");

    let server = start_server(&ws, true).await;
    let (ep_backing, task_backing) =
        mount_remote_endpoint(&server, "worker-backing", &ws.worker_a()).await;
    let backing_target = MountTarget::remote("worker-backing").unwrap();
    let backing_dispatch = server
        .root()
        .get_at::<dyn HostDispatch>(&host_key(
            &backing_target.service_name(SERVICE_HOST_PLATFORM),
        ))
        .expect("backing hostPlatform");
    let info_value = serde_json::to_value(
        dim_agent_capabilities::environment::RemotePlatformClient::from_dispatch(
            backing_target,
            backing_dispatch.clone(),
        )
        .info()
        .await
        .expect("backing hostPlatform info"),
    )
    .unwrap();

    let race_target = MountTarget::remote("worker-info-race").unwrap();
    let info_entered = Arc::new(Notify::new());
    let info_wait = info_entered.notified();
    tokio::pin!(info_wait);
    info_wait.as_mut().enable();
    let (release_info, release_rx) = watch::channel(false);
    let spawn_calls = Arc::new(AtomicUsize::new(0));
    let proxy: Arc<dyn HostDispatch> = Arc::new(GatedInfoPlatformProxy {
        inner: backing_dispatch.clone(),
        info_reply: info_value.clone(),
        info_entered: info_entered.clone(),
        release_info: release_rx,
        spawn_calls: spawn_calls.clone(),
    });
    let manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
        manifest: EnvironmentManifest {
            target: "worker-info-race".into(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.into(),
            home: ws.worker_a().to_string_lossy().into_owned(),
            roots: vec![ws.worker_a().to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
        gate: None,
    });

    let fs_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.service_name(SERVICE_FILE_STORAGE)),
        service: Arc::new(StubFsHost),
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&fs_view).await;
    let platform_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.service_name(SERVICE_HOST_PLATFORM)),
        service: proxy,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&platform_view).await;
    let manifest_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.manifest_name()),
        service: manifest.clone(),
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&manifest_view).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    envs.wait_target(
        &race_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("race target ready");

    let mut probe_client = RpcClient::connect(&server).await;
    let script_for_probe = script.clone();
    let marker_for_probe = marker.clone();
    let probe_task = tokio::spawn(async move {
        probe_client
            .rpc(
                "mcp.test",
                json!({
                    "source": "user",
                    "id": "probe-info-race",
                    "configuration": {
                        "type": "stdio",
                        "command": "node",
                        "args": [script_for_probe],
                        "target": "worker-info-race",
                        "cwd": "~",
                        "env": { "MCP_MARKER_FILE": marker_for_probe }
                    }
                }),
            )
            .await
    });

    tokio::time::timeout(WAIT_TIMEOUT, info_wait)
        .await
        .expect("mcp.test should enter info for ~ cwd");

    manifest_view.dispose().await.unwrap();
    let offline_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while envs.is_online(&race_target) {
        assert!(
            tokio::time::Instant::now() < offline_deadline,
            "target did not transition offline after manifest removal"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let _ = release_info.send(true);

    let probe_reply = tokio::time::timeout(WAIT_TIMEOUT, probe_task)
        .await
        .expect("mcp.test should fail promptly on readiness loss")
        .unwrap();
    assert_eq!(
        probe_reply["error"]["data"]["appError"], "mcp_target_offline",
        "{probe_reply}"
    );
    assert_eq!(
        spawn_calls.load(Ordering::SeqCst),
        0,
        "spawn must not be invoked after readiness drops during info"
    );
    assert!(!marker.exists());

    platform_view.dispose().await.unwrap();

    let manifest_view_v2 = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.manifest_name()),
        service: manifest,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&manifest_view_v2).await;

    let info_entered_v2 = Arc::new(Notify::new());
    let info_wait_v2 = info_entered_v2.notified();
    tokio::pin!(info_wait_v2);
    info_wait_v2.as_mut().enable();
    let (release_info_v2, release_rx_v2) = watch::channel(false);
    let spawn_calls_old = Arc::new(AtomicUsize::new(0));
    let proxy_old: Arc<dyn HostDispatch> = Arc::new(GatedInfoPlatformProxy {
        inner: backing_dispatch.clone(),
        info_reply: info_value,
        info_entered: info_entered_v2.clone(),
        release_info: release_rx_v2,
        spawn_calls: spawn_calls_old.clone(),
    });
    let platform_old = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.service_name(SERVICE_HOST_PLATFORM)),
        service: proxy_old,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&platform_old).await;
    envs.wait_target(
        &race_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("race target ready for dispatch swap");

    let mut swap_client = RpcClient::connect(&server).await;
    let script_for_swap = script.clone();
    let marker_for_swap = marker.clone();
    let swap_task = tokio::spawn(async move {
        swap_client
            .rpc(
                "mcp.test",
                json!({
                    "source": "user",
                    "id": "probe-dispatch-swap",
                    "configuration": {
                        "type": "stdio",
                        "command": "node",
                        "args": [script_for_swap],
                        "target": "worker-info-race",
                        "cwd": "~",
                        "env": { "MCP_MARKER_FILE": marker_for_swap }
                    }
                }),
            )
            .await
    });

    tokio::time::timeout(WAIT_TIMEOUT, info_wait_v2)
        .await
        .expect("mcp.test should enter info before dispatch swap");

    platform_old.dispose().await.unwrap();
    let spawn_calls_new = Arc::new(AtomicUsize::new(0));
    let proxy_new: Arc<dyn HostDispatch> = Arc::new(CountingPlatformProxy {
        inner: backing_dispatch,
        spawn_calls: spawn_calls_new.clone(),
    });
    let platform_new = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&race_target.service_name(SERVICE_HOST_PLATFORM)),
        service: proxy_new,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&platform_new).await;
    envs.wait_target(
        &race_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("race target ready after dispatch swap");
    let _ = release_info_v2.send(true);

    let swap_reply = tokio::time::timeout(WAIT_TIMEOUT, swap_task)
        .await
        .expect("mcp.test should fail promptly on dispatch replacement")
        .unwrap();
    assert_eq!(
        swap_reply["error"]["data"]["appError"], "mcp_target_offline",
        "{swap_reply}"
    );
    assert_eq!(spawn_calls_old.load(Ordering::SeqCst), 0);
    assert_eq!(spawn_calls_new.load(Ordering::SeqCst), 0);
    assert!(!marker.exists());

    platform_new.dispose().await.unwrap();
    manifest_view_v2.dispose().await.unwrap();
    fs_view.dispose().await.unwrap();
    ep_backing.dispose().await.unwrap();
    task_backing.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn stalled_remote_close_stdin_still_kills_child_and_reports_unconfirmed_cleanup() {
    let ws = TempWorkspace::new("stalled-teardown");
    let script = write_stdio_fixture_script(ws.root());
    let marker_kill = ws.worker_a().join("stalled-close-stdin.json");
    let marker_unconfirmed = ws.worker_a().join("unconfirmed-kill.json");

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "stalled-close": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-stalled-close",
                    "cwd": ws.worker_a().to_string_lossy(),
                    "env": {
                        "MCP_MARKER_FILE": &marker_kill,
                        "MCP_LABEL": "stalled-close"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let (ep_backing, task_backing) =
        mount_remote_endpoint(&server, "worker-backing", &ws.worker_a()).await;
    let backing_target = MountTarget::remote("worker-backing").unwrap();
    let backing_dispatch = server
        .root()
        .get_at::<dyn HostDispatch>(&host_key(
            &backing_target.service_name(SERVICE_HOST_PLATFORM),
        ))
        .expect("backing hostPlatform");

    let stalled_close_target = MountTarget::remote("worker-stalled-close").unwrap();
    let close_stdin_calls = Arc::new(AtomicUsize::new(0));
    let kill_calls = Arc::new(AtomicUsize::new(0));
    let stalled_close_proxy: Arc<dyn HostDispatch> = Arc::new(StalledTeardownPlatformProxy {
        inner: backing_dispatch.clone(),
        stall_close_stdin: true,
        stall_kill: false,
        close_stdin_calls: close_stdin_calls.clone(),
        kill_calls: kill_calls.clone(),
    });
    let stalled_close_manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
        manifest: EnvironmentManifest {
            target: "worker-stalled-close".into(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.into(),
            home: ws.worker_a().to_string_lossy().into_owned(),
            roots: vec![ws.worker_a().to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
        gate: None,
    });
    let fs_a = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&stalled_close_target.service_name(SERVICE_FILE_STORAGE)),
        service: Arc::new(StubFsHost),
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&fs_a).await;
    let plat_a = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&stalled_close_target.service_name(SERVICE_HOST_PLATFORM)),
        service: stalled_close_proxy,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&plat_a).await;
    let man_a = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&stalled_close_target.manifest_name()),
        service: stalled_close_manifest,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&man_a).await;

    let unconfirmed_target = MountTarget::remote("worker-unconfirmed-kill").unwrap();
    let unconfirmed_close_calls = Arc::new(AtomicUsize::new(0));
    let unconfirmed_kill_calls = Arc::new(AtomicUsize::new(0));
    let unconfirmed_proxy: Arc<dyn HostDispatch> = Arc::new(StalledTeardownPlatformProxy {
        inner: backing_dispatch,
        stall_close_stdin: true,
        stall_kill: true,
        close_stdin_calls: unconfirmed_close_calls.clone(),
        kill_calls: unconfirmed_kill_calls.clone(),
    });
    let unconfirmed_manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
        manifest: EnvironmentManifest {
            target: "worker-unconfirmed-kill".into(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.into(),
            home: ws.worker_a().to_string_lossy().into_owned(),
            roots: vec![ws.worker_a().to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
        gate: None,
    });
    let fs_b = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&unconfirmed_target.service_name(SERVICE_FILE_STORAGE)),
        service: Arc::new(StubFsHost),
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&fs_b).await;
    let plat_b = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&unconfirmed_target.service_name(SERVICE_HOST_PLATFORM)),
        service: unconfirmed_proxy,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&plat_b).await;
    let man_b = server.root().plugin(Box::new(ProvideDispatchPlugin {
        key: host_key(&unconfirmed_target.manifest_name()),
        service: unconfirmed_manifest,
    }) as Box<dyn DynPlugin>);
    wait_fiber_active(&man_b).await;

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    envs.wait_target(
        &stalled_close_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("stalled-close target ready");
    envs.wait_target(
        &unconfirmed_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("unconfirmed-kill target ready");

    let mut client = RpcClient::connect(&server).await;
    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-stalled-close", "cwd": ws.worker_a().to_string_lossy() }
                ],
                "defaultEnv": "worker-stalled-close"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    let state = client
        .wait_mcp_state(&session_id, "stalled-close", "ready")
        .await;
    assert_eq!(state["state"], "ready");
    let info_kill: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_kill).unwrap()).unwrap();
    let pid_kill = info_kill["pid"].as_i64().unwrap() as i32;
    assert!(process_alive(pid_kill));

    let close_started = tokio::time::Instant::now();
    let _ = tokio::time::timeout(
        Duration::from_secs(6),
        client.ok("session.close", json!({"sessionId": session_id})),
    )
    .await
    .expect("session.close must complete within bounded teardown budget");
    assert!(
        close_started.elapsed() < Duration::from_secs(5),
        "stalled closeStdin must yield to kill before the 5s budget expires (took {:?})",
        close_started.elapsed()
    );
    assert!(
        close_stdin_calls.load(Ordering::SeqCst) >= 1,
        "expected closeStdin attempt"
    );
    assert!(
        kill_calls.load(Ordering::SeqCst) >= 1,
        "expected kill to run after closeStdin stalled"
    );
    wait_process_dead(pid_kill).await;

    let probe_started = tokio::time::Instant::now();
    let probe_unconfirmed = tokio::time::timeout(
        Duration::from_secs(10),
        client.ok(
            "mcp.test",
            json!({
                "source": "user",
                "id": "probe-unconfirmed-cleanup",
                "configuration": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-unconfirmed-kill",
                    "cwd": ws.worker_a().to_string_lossy(),
                    "env": {
                        "MCP_MARKER_FILE": &marker_unconfirmed,
                        "MCP_LABEL": "unconfirmed"
                    }
                }
            }),
        ),
    )
    .await
    .expect("mcp.test must complete within teardown deadline");
    assert_eq!(
        probe_unconfirmed["status"], "failed",
        "unconfirmed termination must not report success: {probe_unconfirmed}"
    );
    assert_eq!(
        probe_unconfirmed["reason"], "cleanup",
        "unconfirmed termination must report cleanup reason: {probe_unconfirmed}"
    );
    assert!(
        probe_started.elapsed() < Duration::from_secs(9),
        "unconfirmed cleanup should remain bounded (took {:?})",
        probe_started.elapsed()
    );
    assert!(unconfirmed_close_calls.load(Ordering::SeqCst) >= 1);
    assert!(unconfirmed_kill_calls.load(Ordering::SeqCst) >= 1);
    let info_unconfirmed: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_unconfirmed).unwrap()).unwrap();
    let pid_unconfirmed = info_unconfirmed["pid"].as_i64().unwrap() as i32;

    man_b.dispose().await.unwrap();
    plat_b.dispose().await.unwrap();
    fs_b.dispose().await.unwrap();
    man_a.dispose().await.unwrap();
    plat_a.dispose().await.unwrap();
    fs_a.dispose().await.unwrap();
    ep_backing.dispose().await.unwrap();
    task_backing.await.unwrap();
    wait_process_dead(pid_unconfirmed).await;
    server.shutdown();
    server.join().await.unwrap();
}

struct TerminateFailedPlatformProxy {
    inner: Arc<dyn HostDispatch>,
    fail_on_graceful_wait: bool,
    kill_calls: Arc<AtomicUsize>,
    settle_calls: Arc<AtomicUsize>,
}

impl HostDispatch for TerminateFailedPlatformProxy {
    fn invoke(&self, method: &str, args: SessionValue) -> Reply {
        let terminate_failed = || {
            serde_json::to_value(WaitReply {
                status: WaitStatus::Failed,
                text: None,
                exit_code: None,
                signal: None,
                duration_ms: 1,
                output_path: None,
                output_bytes: 0,
                output_truncated: false,
                preview: String::new(),
                preview_truncated: false,
                failure: Some(TaskFailure::TerminateFailed {
                    message: "simulated terminate failure".into(),
                }),
                failure_note: None,
            })
            .unwrap()
            .into()
        };
        let still_running = || {
            serde_json::to_value(WaitReply {
                status: WaitStatus::Running,
                text: None,
                exit_code: None,
                signal: None,
                duration_ms: 1,
                output_path: None,
                output_bytes: 0,
                output_truncated: false,
                preview: String::new(),
                preview_truncated: false,
                failure: None,
                failure_note: None,
            })
            .unwrap()
            .into()
        };
        match method {
            "closeStdin" => Ok(json!({}).into()),
            "kill" => {
                self.kill_calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_on_graceful_wait {
                    Ok(json!({}).into())
                } else {
                    Err(rutis_bridge::session::Error::Remote {
                        name: "Failed".into(),
                        message: "simulated kill error".into(),
                        graph: None,
                    })
                }
            }
            "wait" => {
                if self.fail_on_graceful_wait || self.kill_calls.load(Ordering::SeqCst) > 0 {
                    Ok(terminate_failed())
                } else {
                    Ok(still_running())
                }
            }
            "settle" => {
                self.settle_calls.fetch_add(1, Ordering::SeqCst);
                self.inner.invoke(method, args)
            }
            _ => self.inner.invoke(method, args),
        }
    }
}

#[tokio::test]
async fn terminate_failed_on_remote_wait_skips_settle_and_reports_cleanup_error() {
    let ws = TempWorkspace::new("terminate-failed");
    let script = write_stdio_fixture_script(ws.root());
    let marker_forced = ws.worker_a().join("terminate-failed-forced.json");
    let marker_graceful = ws.worker_a().join("terminate-failed-graceful.json");

    let server = start_server(&ws, true).await;
    let (ep_backing, task_backing) =
        mount_remote_endpoint(&server, "worker-backing", &ws.worker_a()).await;
    let backing_target = MountTarget::remote("worker-backing").unwrap();
    let backing_dispatch = server
        .root()
        .get_at::<dyn HostDispatch>(&host_key(
            &backing_target.service_name(SERVICE_HOST_PLATFORM),
        ))
        .expect("backing hostPlatform");

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let mut client = RpcClient::connect(&server).await;

    let mut views = Vec::new();
    let mut spawned_pids = Vec::new();
    for (target_name, fail_on_graceful_wait, marker) in [
        ("worker-term-forced", false, &marker_forced),
        ("worker-term-graceful", true, &marker_graceful),
    ] {
        let target = MountTarget::remote(target_name).unwrap();
        let kill_calls = Arc::new(AtomicUsize::new(0));
        let settle_calls = Arc::new(AtomicUsize::new(0));
        let proxy: Arc<dyn HostDispatch> = Arc::new(TerminateFailedPlatformProxy {
            inner: backing_dispatch.clone(),
            fail_on_graceful_wait,
            kill_calls: kill_calls.clone(),
            settle_calls: settle_calls.clone(),
        });
        let manifest: Arc<dyn HostDispatch> = Arc::new(GatedManifestService {
            manifest: EnvironmentManifest {
                target: target_name.into(),
                os: Os::CURRENT,
                arch: std::env::consts::ARCH.into(),
                home: ws.worker_a().to_string_lossy().into_owned(),
                roots: vec![ws.worker_a().to_string_lossy().into_owned()],
                services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
            },
            gate: None,
        });
        let fs_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
            key: host_key(&target.service_name(SERVICE_FILE_STORAGE)),
            service: Arc::new(StubFsHost),
        }) as Box<dyn DynPlugin>);
        wait_fiber_active(&fs_view).await;
        let plat_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
            key: host_key(&target.service_name(SERVICE_HOST_PLATFORM)),
            service: proxy,
        }) as Box<dyn DynPlugin>);
        wait_fiber_active(&plat_view).await;
        let man_view = server.root().plugin(Box::new(ProvideDispatchPlugin {
            key: host_key(&target.manifest_name()),
            service: manifest,
        }) as Box<dyn DynPlugin>);
        wait_fiber_active(&man_view).await;
        envs.wait_target(
            &target,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("terminate-failed target ready");

        let probe = client
            .ok(
                "mcp.test",
                json!({
                    "source": "user",
                    "id": format!("probe-{target_name}"),
                    "configuration": {
                        "type": "stdio",
                        "command": "node",
                        "args": [&script],
                        "target": target_name,
                        "cwd": ws.worker_a().to_string_lossy(),
                        "env": { "MCP_MARKER_FILE": marker }
                    }
                }),
            )
            .await;
        assert_eq!(
            probe["status"], "failed",
            "{target_name}: TerminateFailed must not report connected: {probe}"
        );
        assert_eq!(
            probe["reason"], "cleanup",
            "{target_name}: TerminateFailed must report cleanup failure: {probe}"
        );
        assert!(
            kill_calls.load(Ordering::SeqCst) >= 1,
            "{target_name}: kill should have been attempted"
        );
        assert_eq!(
            settle_calls.load(Ordering::SeqCst),
            0,
            "{target_name}: settle must not erase a TerminateFailed record"
        );
        let info: Value = serde_json::from_str(&std::fs::read_to_string(marker).unwrap()).unwrap();
        spawned_pids.push(info["pid"].as_i64().unwrap() as i32);
        views.push((man_view, plat_view, fs_view));
    }

    for (man_view, plat_view, fs_view) in views {
        man_view.dispose().await.unwrap();
        plat_view.dispose().await.unwrap();
        fs_view.dispose().await.unwrap();
    }
    ep_backing.dispose().await.unwrap();
    task_backing.await.unwrap();
    for pid in spawned_pids {
        wait_process_dead(pid).await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn remote_target_retirement_preserves_reason_without_unavailable_transient() {
    let ws = TempWorkspace::new("target-retirement-reason");
    let script = write_stdio_fixture_script(ws.root());
    let marker_a = ws.worker_a().join("worker-a.json");
    let marker_default = ws.root().join("session-default.json");

    std::fs::write(
        ws.home().join("mcp.json"),
        json!({
            "mcpServers": {
                "on-worker-a": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "worker-a",
                    "env": {
                        "MCP_MARKER_FILE": &marker_a,
                        "MCP_LABEL": "worker-a"
                    }
                },
                "on-session-default": {
                    "type": "stdio",
                    "command": "node",
                    "args": [&script],
                    "target": "session_default",
                    "env": {
                        "MCP_MARKER_FILE": &marker_default,
                        "MCP_LABEL": "session-default"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = start_server(&ws, true).await;
    let (ep_a, task_a) = mount_remote_endpoint(&server, "worker-a", &ws.worker_a()).await;
    let (ep_b, task_b) = mount_remote_endpoint(&server, "worker-b", &ws.worker_b()).await;

    let mut client = RpcClient::connect(&server).await;
    let session = client
        .ok(
            "session.create",
            json!({
                "envs": [
                    { "target": "worker-a", "cwd": ws.worker_a().to_string_lossy() }
                ],
                "defaultEnv": "worker-a"
            }),
        )
        .await;
    let session_id = session["sessionId"].as_str().unwrap().to_owned();

    let _ = client
        .wait_mcp_state(&session_id, "on-worker-a", "ready")
        .await;
    let _ = client
        .wait_mcp_state(&session_id, "on-session-default", "ready")
        .await;
    let pid_a = serde_json::from_str::<Value>(&std::fs::read_to_string(&marker_a).unwrap()).unwrap()
        ["pid"]
        .as_i64()
        .unwrap() as i32;
    let pid_default_a = serde_json::from_str::<Value>(
        &std::fs::read_to_string(&marker_default).unwrap(),
    )
    .unwrap()["pid"]
        .as_i64()
        .unwrap() as i32;

    let live_session = server
        .agent()
        .expect("agent")
        .get_session(&session_id)
        .expect("live session");
    let mcp_session = live_session
        .session_service::<McpSession>()
        .expect("McpSession");
    let observed = Arc::new(std::sync::Mutex::new(Vec::<(String, McpSourceState)>::new()));
    let recorded = observed.clone();
    let watched_session = mcp_session.clone();
    let listener = server
        .root()
        .listen::<McpStateChanged>()
        .name(session_state_changes(&session_id))
        .on(move |_, _| {
            let state = watched_session.state();
            let mut log = recorded.lock().unwrap();
            for (id, status) in state.servers {
                log.push((id, status));
            }
            async { Ok(None) }
        })
        .unwrap();

    let _ = client
        .ok(
            "session.env.attach",
            json!({
                "sessionId": session_id,
                "target": "worker-b",
                "cwd": ws.worker_b().to_string_lossy(),
                "makeDefault": true
            }),
        )
        .await;
    wait_process_dead(pid_default_a).await;
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    let pid_default_b = loop {
        if let Ok(raw) = std::fs::read_to_string(&marker_default)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val["cwd"].as_str() == Some(ws.worker_b().to_str().unwrap())
        {
            break val["pid"].as_i64().unwrap() as i32;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session_default did not move to worker-b"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let _ = client
        .wait_mcp_state(&session_id, "on-session-default", "ready")
        .await;
    {
        let states = std::mem::take(&mut *observed.lock().unwrap());
        for (id, state) in &states {
            if id == "on-session-default" {
                assert!(
                    !matches!(state, McpSourceState::Failed { .. }),
                    "live default target switch must not emit Failed state: {states:?}"
                );
            }
        }
    }

    let _ = client
        .ok(
            "session.env.detach",
            json!({
                "sessionId": session_id,
                "target": "worker-a"
            }),
        )
        .await;
    wait_process_dead(pid_a).await;
    let detached = client
        .wait_mcp_state(&session_id, "on-worker-a", "failed")
        .await;
    assert!(
        detached["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not allowed"),
        "{detached}"
    );
    {
        let states = std::mem::take(&mut *observed.lock().unwrap());
        for (id, state) in &states {
            if id == "on-worker-a"
                && let McpSourceState::Failed { message } = state
            {
                assert!(
                    message.contains("not allowed"),
                    "unexpected Failed message on detach: {message} (all: {states:?})"
                );
            }
        }
    }

    let mcp_ops = server
        .root()
        .get_at::<McpOperations>(&dim_app_server::mcp::management_key())
        .expect("McpOperations");
    ep_b.dispose().await.unwrap();
    mcp_ops.refresh();
    task_b.await.unwrap();
    wait_process_dead(pid_default_b).await;
    let offline = client
        .wait_mcp_state(&session_id, "on-session-default", "failed")
        .await;
    assert!(
        offline["message"]
            .as_str()
            .unwrap_or_default()
            .contains("offline"),
        "{offline}"
    );
    {
        let states = std::mem::take(&mut *observed.lock().unwrap());
        for (id, state) in &states {
            if id == "on-session-default"
                && let McpSourceState::Failed { message } = state
            {
                assert!(
                    message.contains("offline"),
                    "unexpected Failed message on remote disconnect: {message} (all: {states:?})"
                );
            }
        }
    }

    let _ = listener.dispose().await;
    let _ = client
        .ok("session.close", json!({"sessionId": session_id}))
        .await;
    ep_a.dispose().await.unwrap();
    task_a.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}
