use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    defaults::adapters::EchoModel,
    environment::{MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM},
    file_storage::ReadReply,
    history::HistoryRenderer,
    host::{
        HostError, HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason,
        ModelStream,
    },
    host_platform::FileToolBoundary,
    model_provider::ModelProviderPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, CollaborationRole, Session as RuntimeSession, testing::chain_events,
};
use dim_agent_types::{
    AgentEvent, CollaborationOutcome, EventKind, MessageContent, MessagePart, ModelRequest, Role,
    ToolContent, ToolMode,
};
use dim_app_server::connection::links::{
    LinkRow, archive_filename_for_current_host, lookup_official_plugin, read_links_file,
};
use dim_app_server::environment::{EnvironmentError, ExecutionEnvironments};
use dim_app_server::{
    CollaborationMembers, MemberCall, MemberError, MemberReply, RunningServer, ServerConfig, serve,
};
use dim_endpoint::{EndpointConfig, EndpointLinksConfig, mount_endpoint_plugins, start_links};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, FiberView, Key, TypeKey};
use rutis_bridge::channel::PeerId;
use rutis_bridge::session::{Value as SessionValue, call_service, settle};
use rutis_bridge::{LocalId, Session, memory};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
use tokio_util::sync::CancellationToken;

const WAIT_TIMEOUT: Duration = Duration::from_secs(20);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = PathBuf::from("/tmp").join(format!("dim-links-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir.canonicalize().expect("canonicalize scratch dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct IdleModel;

impl ModelDriver for IdleModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let message_id = format!("done-{}", uuid::Uuid::new_v4());
        let chunks = vec![
            Ok(ModelChunk::MessageStart {
                message_id: message_id.clone(),
            }),
            Ok(ModelChunk::Text("done".into())),
            Ok(ModelChunk::TextEnd),
            Ok(ModelChunk::MessageStop {
                message_id,
                reason: ModelStopReason::EndTurn,
            }),
        ];
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
}

impl Client {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .expect("connect unix socket");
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
        assert!(hello.get("error").is_none(), "hello failed: {hello}");
        client
    }

    async fn connect_with_features(server: &RunningServer, features: &[&str]) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .expect("connect unix socket");
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": 4, "clientKind": "other", "features": features}),
            )
            .await;
        assert!(hello.get("error").is_none(), "hello failed: {hello}");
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
            .expect("write rpc request");
        let stream = &mut self.stream;
        tokio::time::timeout(WAIT_TIMEOUT, async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let message: Value = serde_json::from_str(&line).unwrap();
                if message.get("id") == Some(&json!(target_id)) {
                    return message;
                }
            }
        })
        .await
        .expect("rpc timed out")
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

fn test_models() -> Arc<AimuxModels> {
    Arc::new(
        AimuxModels::from_config(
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
        .unwrap(),
    )
}

async fn start_server(
    base: &Path,
    workspace: &Path,
    customize: impl FnOnce(&mut ServerConfig),
) -> RunningServer {
    start_server_with_model(base, workspace, Arc::new(IdleModel), customize).await
}

async fn start_server_with_model(
    base: &Path,
    workspace: &Path,
    model: Arc<dyn ModelDriver>,
    customize: impl FnOnce(&mut ServerConfig),
) -> RunningServer {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(base).unwrap();
    std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(workspace).unwrap();
    let user_home = base.join("user");
    std::fs::create_dir_all(&user_home).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: base.join("outputs"),
        },
        Default::default(),
    );
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    let mut config = ServerConfig {
        unix_path: Some(base.join("server.sock")),
        websocket_address: None,
        target_home: Some(base.join("native")),
        platform_home: Some(user_home),
        file_roots: vec![workspace.to_path_buf()],
        model_catalog: Some(test_models()),
        session_defaults: dim_agent_runtime::SessionConfig {
            tools: None,
            ..Default::default()
        },
        tool_modes: vec![ToolMode::Normal],
        startup_timeout: Duration::from_secs(30),
        ..Default::default()
    };
    customize(&mut config);
    serve(builder, config).await.expect("start app server")
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes process existence without delivering a signal.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn wait_for_pid_file(path: &Path) -> i32 {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<i32>()
            && pid > 0
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_process_exited(pid: i32) {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while process_alive(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for process {pid} to exit"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn never_cancel_callback() -> SessionValue {
    let pending = SessionValue::future(std::future::pending::<
        Result<SessionValue, rutis_bridge::session::Error>,
    >());
    SessionValue::callback(move |_| Ok(pending.clone()))
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

#[tokio::test]
async fn remote_app_server_expose_env_mounts_without_colliding_local() {
    let scratch = ScratchDir::new("expose-env");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");
    std::fs::create_dir_all(&a_work).unwrap();
    std::fs::create_dir_all(&b_work).unwrap();
    std::fs::write(a_work.join("marker.txt"), "from-app-a").unwrap();
    std::fs::write(b_work.join("marker.txt"), "from-app-b").unwrap();

    let server_a = start_server(&a_base, &a_work, |cfg| {
        cfg.peer_id = Some("app-a".into());
    })
    .await;
    let b_user_home = b_base.join("user");
    std::fs::create_dir_all(&b_user_home).unwrap();
    let b_work_canonical = b_work.canonicalize().unwrap();
    let b_home_canonical = b_user_home.canonicalize().unwrap();
    let server_b = start_server(&b_base, &b_work, |cfg| {
        cfg.expose_env = Some("vps-b".into());
        cfg.workspace_boundary = Some(FileToolBoundary {
            workspace: b_work_canonical.clone(),
            home: b_home_canonical.clone(),
            write_roots: Vec::new(),
            read_only_roots: Vec::new(),
        });
    })
    .await;

    let (ch_a, ch_b) = memory::pair();
    let session_b = server_b.root().plugin(Session::new(ch_b));
    let session_a = server_a.root().plugin(Session::new(ch_a));
    wait_fiber_active(&session_a).await;
    wait_fiber_active(&session_b).await;

    let envs_a = server_a
        .service::<ExecutionEnvironments>()
        .expect("server A ExecutionEnvironments");
    let envs_b = server_b
        .service::<ExecutionEnvironments>()
        .expect("server B ExecutionEnvironments");
    let target_b = MountTarget::remote("vps-b").unwrap();
    let snap_b = envs_a
        .wait_target(
            &target_b,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("vps-b mounted on server A");
    assert_eq!(snap_b.manifest.as_ref().unwrap().target, "vps-b");

    let mut client_a = Client::connect(&server_a).await;
    let list_a = client_a.rpc("environments.list", json!({})).await;
    assert!(list_a.get("error").is_none(), "{list_a}");
    let targets_a: Vec<&str> = list_a["result"]["environments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["target"].as_str())
        .collect();
    assert!(
        targets_a.contains(&"local") && targets_a.contains(&"vps-b"),
        "server A environments: {list_a}"
    );

    let read_a_local: ReadReply = envs_a
        .call(
            &MountTarget::Local,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": a_work.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("read server A local marker");
    assert_eq!(
        String::from_utf8(read_a_local.data.unwrap().decode().unwrap()).unwrap(),
        "from-app-a"
    );

    let read_a_remote: ReadReply = envs_a
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": b_work.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("read server B exposed marker from A");
    assert_eq!(
        String::from_utf8(read_a_remote.data.unwrap().decode().unwrap()).unwrap(),
        "from-app-b"
    );

    let read_b_local: ReadReply = envs_b
        .call(
            &MountTarget::Local,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": b_work.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("server B own local env stays intact");
    assert_eq!(
        String::from_utf8(read_b_local.data.unwrap().decode().unwrap()).unwrap(),
        "from-app-b"
    );

    let staged_dir = b_home_canonical.join(".dim").join("exec");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged_file = staged_dir.join("out.txt");
    std::fs::write(&staged_file, "exec-output-from-b").unwrap();
    let staged_read: Value = envs_a
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "workspaceRead",
            (json!({
                "cwd": b_work_canonical.to_string_lossy(),
                "input": { "path": staged_file.to_string_lossy() },
                "boundary": null
            }),),
        )
        .await
        .expect("exposed app-server boundary must allow reading .dim/exec");
    assert!(
        staged_read.to_string().contains("exec-output-from-b"),
        "{staged_read}"
    );

    let _ = session_a.dispose().await;
    let _ = session_b.dispose().await;
    envs_a
        .wait_removed(&target_b, WAIT_TIMEOUT)
        .await
        .expect("vps-b removed after disconnect");
    assert!(envs_a.is_online(&MountTarget::Local));
    assert!(envs_b.is_online(&MountTarget::Local));

    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[tokio::test]
async fn disconnect_preserves_remote_process_and_reconnect_can_stop_it_while_shutdown_kills_it() {
    let scratch = ScratchDir::new("disconnect-proc");
    let a_base = scratch.path().join("app-a");
    let a_work = a_base.join("workspace");
    let ep_a_dir = scratch.path().join("ep-a");
    let ep_b_dir = scratch.path().join("ep-b");
    std::fs::create_dir_all(&ep_a_dir).unwrap();
    std::fs::create_dir_all(&ep_b_dir).unwrap();
    std::fs::write(ep_b_dir.join("marker.txt"), "healthy-b").unwrap();

    let server_a = start_server(&a_base, &a_work, |cfg| {
        cfg.peer_id = Some("app-a".into());
    })
    .await;
    let envs = server_a
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");

    let ep_a_root = Ctx::root().unwrap();
    ep_a_root
        .provide(LocalId(PeerId::new("worker-a").unwrap()))
        .unwrap();
    let mounted_a = mount_endpoint_plugins(
        &ep_a_root,
        &EndpointConfig::remote("worker-a", vec![ep_a_dir.clone()], Some(ep_a_dir.clone()))
            .unwrap(),
    )
    .await
    .unwrap();

    let ep_b_root = Ctx::root().unwrap();
    ep_b_root
        .provide(LocalId(PeerId::new("worker-b").unwrap()))
        .unwrap();
    let mounted_b = mount_endpoint_plugins(
        &ep_b_root,
        &EndpointConfig::remote("worker-b", vec![ep_b_dir.clone()], Some(ep_b_dir.clone()))
            .unwrap(),
    )
    .await
    .unwrap();

    let (ch_a_server, ch_a_ep) = memory::pair();
    let ep_a_session = ep_a_root.plugin(Session::new(ch_a_ep));
    let server_a_session_a = server_a.root().plugin(Session::new(ch_a_server));
    wait_fiber_active(&server_a_session_a).await;
    wait_fiber_active(&ep_a_session).await;

    let (ch_b_server, ch_b_ep) = memory::pair();
    let ep_b_session = ep_b_root.plugin(Session::new(ch_b_ep));
    let server_a_session_b = server_a.root().plugin(Session::new(ch_b_server));
    wait_fiber_active(&server_a_session_b).await;
    wait_fiber_active(&ep_b_session).await;

    let target_a = MountTarget::remote("worker-a").unwrap();
    let target_b = MountTarget::remote("worker-b").unwrap();
    envs.wait_target(
        &target_a,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .unwrap();
    envs.wait_target(
        &target_b,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .unwrap();

    let out_dir = ep_a_dir.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let pid1_file = ep_a_dir.join("pid1.txt");
    let platform_a = envs.resolve(&target_a, SERVICE_HOST_PLATFORM).unwrap();
    let spawn1 = settle(
        platform_a
            .invoke(
                "spawn",
                SessionValue::List(vec![
                    json!({
                        "taskId": "survive-disconnect",
                        "command": format!("echo $$ > {} && exec sleep 30", pid1_file.display()),
                        "cwd": ep_a_dir.to_string_lossy(),
                        "workspace": ep_a_dir.to_string_lossy(),
                        "roots": [],
                        "outputDir": out_dir.to_string_lossy(),
                        "timeoutMs": 30000
                    })
                    .into(),
                    never_cancel_callback(),
                ]),
            )
            .expect("spawn task 1"),
    )
    .await
    .expect("spawn task 1 reply");
    assert_eq!(spawn1.json().unwrap()["taskId"], "survive-disconnect");
    let pid1 = wait_for_pid_file(&pid1_file).await;
    assert!(process_alive(pid1), "task 1 pid {pid1} must be running");

    let _ = server_a_session_a.dispose().await;
    let _ = ep_a_session.dispose().await;
    envs.wait_removed(&target_a, WAIT_TIMEOUT)
        .await
        .expect("worker-a removed on disconnect");

    let offline = envs
        .call::<Value>(&target_a, SERVICE_HOST_PLATFORM, "info", ())
        .await;
    assert!(
        matches!(offline, Err(EnvironmentError::TargetNotMounted { .. })),
        "offline call must fail cleanly: {offline:?}"
    );

    let read_b: ReadReply = envs
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": ep_b_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("worker-b must remain healthy when worker-a disconnects");
    assert_eq!(
        String::from_utf8(read_b.data.unwrap().decode().unwrap()).unwrap(),
        "healthy-b"
    );
    assert!(
        process_alive(pid1),
        "disconnect must preserve remote process pid {pid1}"
    );

    let (ch_a_server2, ch_a_ep2) = memory::pair();
    let ep_a_session2 = ep_a_root.plugin(Session::new(ch_a_ep2));
    let server_a_session_a2 = server_a.root().plugin(Session::new(ch_a_server2));
    wait_fiber_active(&server_a_session_a2).await;
    wait_fiber_active(&ep_a_session2).await;
    envs.wait_target(
        &target_a,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-a reconnected");

    envs.call::<()>(
        &target_a,
        SERVICE_HOST_PLATFORM,
        "kill",
        (json!({ "taskId": "survive-disconnect" }),),
    )
    .await
    .expect("kill preserved task after reconnect");
    wait_process_exited(pid1).await;

    let pid2_file = ep_a_dir.join("pid2.txt");
    let platform_a2 = envs.resolve(&target_a, SERVICE_HOST_PLATFORM).unwrap();
    let _ = settle(
        platform_a2
            .invoke(
                "spawn",
                SessionValue::List(vec![
                    json!({
                        "taskId": "killed-on-shutdown",
                        "command": format!("echo $$ > {} && exec sleep 30", pid2_file.display()),
                        "cwd": ep_a_dir.to_string_lossy(),
                        "workspace": ep_a_dir.to_string_lossy(),
                        "roots": [],
                        "outputDir": out_dir.to_string_lossy(),
                        "timeoutMs": 30000
                    })
                    .into(),
                    never_cancel_callback(),
                ]),
            )
            .expect("spawn task 2"),
    )
    .await
    .expect("spawn task 2 reply");
    let pid2 = wait_for_pid_file(&pid2_file).await;
    assert!(process_alive(pid2), "task 2 pid {pid2} must be running");

    let _ = server_a_session_a2.dispose().await;
    let _ = ep_a_session2.dispose().await;
    mounted_a.dispose().await;
    let _ = ep_a_root.shutdown().await;
    wait_process_exited(pid2).await;

    let _ = server_a_session_b.dispose().await;
    let _ = ep_b_session.dispose().await;
    mounted_b.dispose().await;
    let _ = ep_b_root.shutdown().await;
    server_a.shutdown();
    server_a.join().await.unwrap();
}

#[tokio::test]
async fn links_management_rpc_persists_validates_and_survives_restart() {
    let scratch = ScratchDir::new("links-rpc");
    let base = scratch.path().join("app");
    let work = base.join("workspace");
    let links_path = scratch.path().join("links.json");
    let go_dir = scratch.path().join("go-plugins");
    std::fs::create_dir_all(&go_dir).unwrap();

    let server = start_server(&base, &work, |cfg| {
        cfg.links_file = Some(links_path.clone());
        cfg.go_plugin_dirs = vec![go_dir.clone()];
    })
    .await;
    let mut client = Client::connect(&server).await;

    let initial = client.rpc("environments.links.list", json!({})).await;
    assert!(initial.get("error").is_none(), "{initial}");
    assert_eq!(initial["result"]["links"], json!([]));

    let invalid = client
        .rpc(
            "environments.links.set",
            json!({
                "id": "../escape",
                "name": "go:link-websocket-dial",
                "config": {},
                "enabled": false
            }),
        )
        .await;
    assert!(
        invalid.get("error").is_some(),
        "invalid link id must be rejected: {invalid}"
    );
    assert!(!links_path.exists());

    let disabled = client
        .rpc(
            "environments.links.set",
            json!({
                "id": "vps-ws",
                "name": "go:link-websocket-dial",
                "config": { "address": "wss://127.0.0.1:9443/rutis", "tokenFile": "/tmp/tok" },
                "enabled": false
            }),
        )
        .await;
    assert!(disabled.get("error").is_none(), "{disabled}");
    assert_eq!(disabled["result"]["state"], "disabled");

    let unresolved = client
        .rpc(
            "environments.links.set",
            json!({
                "id": "vps-ws",
                "name": "go:link-websocket-dial",
                "config": { "address": "wss://127.0.0.1:9443/rutis", "tokenFile": "/tmp/tok" },
                "enabled": true
            }),
        )
        .await;
    assert!(unresolved.get("error").is_none(), "{unresolved}");
    assert_eq!(unresolved["result"]["state"], "unresolved");
    assert!(unresolved["result"]["error"].is_string());

    let persisted = read_links_file(&links_path).unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].id, "vps-ws");
    assert!(persisted[0].enabled);

    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&links_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "links.json must be written with mode 0600");
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let restarted = start_server(&base, &work, |cfg| {
        cfg.links_file = Some(links_path.clone());
        cfg.go_plugin_dirs = vec![go_dir.clone()];
    })
    .await;
    let mut client2 = Client::connect(&restarted).await;
    let after_restart = client2.rpc("environments.links.list", json!({})).await;
    assert!(after_restart.get("error").is_none(), "{after_restart}");
    assert_eq!(
        after_restart["result"]["links"].as_array().unwrap().len(),
        1
    );
    assert_eq!(after_restart["result"]["links"][0]["id"], "vps-ws");
    assert_eq!(after_restart["result"]["links"][0]["state"], "unresolved");

    let removed = client2
        .rpc("environments.links.remove", json!({ "id": "vps-ws" }))
        .await;
    assert!(removed.get("error").is_none(), "{removed}");
    assert_eq!(removed["result"]["removed"], true);
    assert!(read_links_file(&links_path).unwrap().is_empty());

    let missing = client2
        .rpc("environments.links.remove", json!({ "id": "vps-ws" }))
        .await;
    assert!(missing.get("error").is_some(), "{missing}");

    drop(client2);
    restarted.shutdown();
    restarted.join().await.unwrap();
}

fn prepare_link_websocket_binary(dest: &Path) -> Option<PathBuf> {
    if let Ok(existing) = std::env::var("DIM_TEST_LINK_WEBSOCKET_BIN") {
        let path = PathBuf::from(existing);
        if path.is_file() {
            std::fs::copy(&path, dest).expect("copy DIM_TEST_LINK_WEBSOCKET_BIN");
            return Some(dest.to_path_buf());
        }
    }
    let go_ok = std::process::Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !go_ok {
        return None;
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent()?.parent()?;
    let rutis_network = workspace_root.parent()?.join("rutis-network");
    if !rutis_network.join(".git").exists() {
        return None;
    }
    let has_origin_main = std::process::Command::new("git")
        .args([
            "-C",
            rutis_network.to_str()?,
            "rev-parse",
            "--verify",
            "origin/main",
        ])
        .output()
        .is_ok_and(|out| out.status.success());
    let git_ref = if has_origin_main {
        "origin/main"
    } else {
        "HEAD"
    };

    let build_root = dest.parent()?.join("rutis-network-src");
    std::fs::create_dir_all(&build_root).ok()?;
    let archive = std::process::Command::new("git")
        .args([
            "-C",
            rutis_network.to_str()?,
            "archive",
            "--format=tar",
            git_ref,
        ])
        .output()
        .ok()?;
    if !archive.status.success() {
        return None;
    }
    let mut tar = std::process::Command::new("tar")
        .args(["-xf", "-", "-C", build_root.to_str()?])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    {
        use std::io::Write;
        tar.stdin.as_mut()?.write_all(&archive.stdout).ok()?;
    }
    if !tar.wait().ok()?.success() {
        return None;
    }
    let ws_dir = build_root.join("link").join("websocket");
    if !ws_dir.join("go.mod").is_file() {
        return None;
    }
    let built = std::process::Command::new("go")
        .current_dir(&ws_dir)
        .args(["build", "-o", dest.to_str()?, "./cmd/link-websocket"])
        .output()
        .ok()?;
    if !built.status.success() {
        panic!(
            "failed to build rutis-network link-websocket: {}",
            String::from_utf8_lossy(&built.stderr)
        );
    }
    Some(dest.to_path_buf())
}

#[tokio::test]
async fn real_rutis_network_link_websocket_connects_endpoint_and_remote_app_server() {
    let scratch = ScratchDir::new("real-ws-link");
    let go_plugins = scratch.path().join("go-plugins");
    std::fs::create_dir_all(&go_plugins).unwrap();
    let binary_path = go_plugins.join("link-websocket");
    if prepare_link_websocket_binary(&binary_path).is_none() {
        eprintln!(
            "skipping real_rutis_network_link_websocket_connects_endpoint_and_remote_app_server: \
             set DIM_TEST_LINK_WEBSOCKET_BIN or provide Go + sibling ../rutis-network"
        );
        return;
    }

    let tls_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("websocket_link_tls");
    let ca_pem = tls_dir.join("ca.pem").canonicalize().unwrap();
    let server_pem = tls_dir.join("server.pem").canonicalize().unwrap();
    let server_key = tls_dir.join("server-key.pem").canonicalize().unwrap();
    let token_file = scratch.path().join("shared.token");
    std::fs::write(&token_file, "dim-rutis-network-test-token-123456\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let ep_port = free_loopback_port();
    let app_b_port = free_loopback_port();
    let ep_addr = format!("wss://127.0.0.1:{ep_port}/rutis");
    let app_b_addr = format!("wss://127.0.0.1:{app_b_port}/rutis");

    let ep_dir = scratch.path().join("edge-ep");
    std::fs::create_dir_all(&ep_dir).unwrap();
    std::fs::write(ep_dir.join("marker.txt"), "from-real-ws-endpoint").unwrap();
    let endpoint = start_links(EndpointLinksConfig {
        endpoint: EndpointConfig::remote("edge-ep", vec![ep_dir.clone()], Some(ep_dir.clone()))
            .unwrap(),
        peer_id: Some("edge-ep".into()),
        go_plugin_dirs: vec![go_plugins.clone()],
        link_rows: vec![LinkRow {
            id: "listen-a".into(),
            name: "go:link-websocket-listen".into(),
            config: json!({
                "address": ep_addr,
                "cert": server_pem.to_string_lossy(),
                "key": server_key.to_string_lossy(),
                "tokenFile": token_file.to_string_lossy(),
            }),
            enabled: true,
        }],
        project_dir: ep_dir.clone(),
    })
    .await
    .expect("start dim-endpoint with real link-websocket-listen");

    let b_base = scratch.path().join("app-b");
    let b_work = b_base.join("workspace");
    std::fs::create_dir_all(&b_work).unwrap();
    std::fs::write(b_work.join("marker.txt"), "from-real-ws-app-b").unwrap();
    let server_b = start_server(&b_base, &b_work, |cfg| {
        cfg.expose_env = Some("app-b".into());
        cfg.go_plugin_dirs = vec![go_plugins.clone()];
        cfg.link_rows = vec![LinkRow {
            id: "listen-a".into(),
            name: "go:link-websocket-listen".into(),
            config: json!({
                "address": app_b_addr,
                "cert": server_pem.to_string_lossy(),
                "key": server_key.to_string_lossy(),
                "tokenFile": token_file.to_string_lossy(),
            }),
            enabled: true,
        }];
    })
    .await;

    let a_base = scratch.path().join("app-a");
    let a_work = a_base.join("workspace");
    let a_go_plugins = scratch.path().join("app-a-go-plugins");
    std::fs::create_dir_all(&a_work).unwrap();
    std::fs::create_dir_all(&a_go_plugins).unwrap();
    std::fs::write(a_work.join("marker.txt"), "from-real-ws-app-a").unwrap();

    let ws_plugin = lookup_official_plugin("websocket").expect("official websocket plugin");
    let ws_archive_name =
        archive_filename_for_current_host(ws_plugin).expect("host archive filename");
    let real_ws_bytes = std::fs::read(&binary_path).expect("read compiled link-websocket");
    let ws_archive = build_tar_gz("plugins/go/link-websocket", &real_ws_bytes);
    let ws_sha = sha256_hex(&ws_archive);
    let (mock_url, mock_task) = spawn_mock_release_server(vec![
        (
            "SHA256SUMS".to_owned(),
            format!("{ws_sha}  {ws_archive_name}\n").into_bytes(),
        ),
        (ws_archive_name, ws_archive),
    ])
    .await;

    let server_a = start_server(&a_base, &a_work, |cfg| {
        cfg.peer_id = Some("app-a".into());
        cfg.go_plugin_dirs = vec![a_go_plugins.clone()];
    })
    .await;

    let mut client_a = Client::connect(&server_a).await;
    let unresolved_edge = client_a
        .rpc(
            "environments.links.set",
            json!({
                "id": "to-edge-ep",
                "name": "go:link-websocket-dial",
                "config": {
                    "address": ep_addr,
                    "ca": ca_pem.to_string_lossy(),
                    "tokenFile": token_file.to_string_lossy(),
                },
                "enabled": true,
                "autoInstall": false,
            }),
        )
        .await;
    assert!(
        unresolved_edge.get("error").is_none(),
        "add unresolved edge-ep link: {unresolved_edge}"
    );
    assert_eq!(unresolved_edge["result"]["state"], "unresolved");

    let installed_ws = client_a
        .rpc(
            "environments.links.install",
            json!({
                "plugin": "websocket",
                "releaseUrl": mock_url,
            }),
        )
        .await;
    assert!(
        installed_ws.get("error").is_none(),
        "install link-websocket: {installed_ws}"
    );
    assert_eq!(installed_ws["result"]["alreadyInstalled"], false);

    let added_b = client_a
        .rpc(
            "environments.links.set",
            json!({
                "id": "to-app-b",
                "name": "go:link-websocket-dial",
                "config": {
                    "address": app_b_addr,
                    "ca": ca_pem.to_string_lossy(),
                    "tokenFile": token_file.to_string_lossy(),
                },
                "enabled": true,
                "autoInstall": true,
                "releaseUrl": mock_url,
            }),
        )
        .await;
    assert!(
        added_b.get("error").is_none(),
        "add link to-app-b: {added_b}"
    );
    assert!(
        a_go_plugins.join("link-websocket").is_file(),
        "install must place link-websocket into server A plugins/go"
    );

    let envs_a = server_a
        .service::<ExecutionEnvironments>()
        .expect("server A ExecutionEnvironments");
    let target_ep = MountTarget::remote("edge-ep").unwrap();
    let target_b = MountTarget::remote("app-b").unwrap();

    envs_a
        .wait_target(
            &target_ep,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("edge-ep mounted over real link-websocket");
    envs_a
        .wait_target(
            &target_b,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("app-b mounted over real link-websocket");

    let links_status = client_a.rpc("environments.links.list", json!({})).await;
    assert!(links_status.get("error").is_none(), "{links_status}");
    assert!(
        links_status["result"]["goRuntimes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rt| rt["name"] == "go-link-websocket" && rt["state"] == "running"),
        "expected go-link-websocket running: {links_status}"
    );

    for (target, file, expected) in [
        (
            &MountTarget::Local,
            a_work.join("marker.txt"),
            "from-real-ws-app-a",
        ),
        (
            &target_ep,
            ep_dir.join("marker.txt"),
            "from-real-ws-endpoint",
        ),
        (&target_b, b_work.join("marker.txt"), "from-real-ws-app-b"),
    ] {
        let read: ReadReply = envs_a
            .call(
                target,
                SERVICE_FILE_STORAGE,
                "read",
                (json!({ "path": file.to_string_lossy() }),),
            )
            .await
            .unwrap_or_else(|error| panic!("read on {target}: {error}"));
        assert_eq!(
            String::from_utf8(read.data.unwrap().decode().unwrap()).unwrap(),
            expected
        );
    }

    let out_dir = ep_dir.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let pid_file = ep_dir.join("ws-proc.pid");
    let platform_ep = envs_a.resolve(&target_ep, SERVICE_HOST_PLATFORM).unwrap();
    let _ = settle(
        platform_ep
            .invoke(
                "spawn",
                SessionValue::List(vec![
                    json!({
                        "taskId": "ws-survive",
                        "command": format!("echo $$ > {} && exec sleep 30", pid_file.display()),
                        "cwd": ep_dir.to_string_lossy(),
                        "workspace": ep_dir.to_string_lossy(),
                        "roots": [],
                        "outputDir": out_dir.to_string_lossy(),
                        "timeoutMs": 30000
                    })
                    .into(),
                    never_cancel_callback(),
                ]),
            )
            .expect("spawn over real ws"),
    )
    .await
    .expect("spawn over real ws reply");
    let pid = wait_for_pid_file(&pid_file).await;
    assert!(process_alive(pid));

    let removed = client_a
        .rpc("environments.links.remove", json!({ "id": "to-edge-ep" }))
        .await;
    assert!(removed.get("error").is_none(), "{removed}");
    envs_a
        .wait_removed(&target_ep, WAIT_TIMEOUT)
        .await
        .expect("edge-ep offline after link removal");
    assert!(envs_a.is_online(&target_b), "app-b must stay online");
    assert!(
        process_alive(pid),
        "process {pid} on edge-ep must survive WSS link removal"
    );

    let readded = client_a
        .rpc(
            "environments.links.set",
            json!({
                "id": "to-edge-ep",
                "name": "go:link-websocket-dial",
                "config": {
                    "address": ep_addr,
                    "ca": ca_pem.to_string_lossy(),
                    "tokenFile": token_file.to_string_lossy(),
                },
                "enabled": true
            }),
        )
        .await;
    assert!(readded.get("error").is_none(), "{readded}");
    if let Err(error) = envs_a
        .wait_target(
            &target_ep,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
    {
        let links_after = client_a.rpc("environments.links.list", json!({})).await;
        let envs_list = envs_a.list().await;
        let ep_plugins: Vec<_> = endpoint
            .root()
            .diagnostics()
            .plugins
            .into_iter()
            .map(|p| format!("{}:{:?}({:?})", p.name, p.state, p.error))
            .collect();
        let a_plugins: Vec<_> = server_a
            .diagnostics()
            .plugins
            .into_iter()
            .filter(|p| {
                p.name.contains("edge-ep") || p.name.contains("link") || p.name.contains("session")
            })
            .map(|p| format!("{}:{:?}({:?})", p.name, p.state, p.error))
            .collect();
        panic!(
            "edge-ep reconnected over real link-websocket: {error:?}\nlinks_after={links_after}\nenvs_list={envs_list:?}\nep_plugins={ep_plugins:?}\na_plugins={a_plugins:?}"
        );
    }

    envs_a
        .call::<()>(
            &target_ep,
            SERVICE_HOST_PLATFORM,
            "kill",
            (json!({ "taskId": "ws-survive" }),),
        )
        .await
        .expect("kill surviving task over reconnected WSS");
    wait_process_exited(pid).await;

    drop(client_a);
    mock_task.abort();
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
    endpoint.shutdown().await;
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn build_tar_gz(entry_path: &str, payload: &[u8]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, entry_path, payload)
        .unwrap();
    let encoder = builder.into_inner().unwrap();
    encoder.finish().unwrap()
}

async fn spawn_mock_release_server(
    files: Vec<(String, Vec<u8>)>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};
    use std::collections::HashMap;
    let map: Arc<HashMap<String, Vec<u8>>> = Arc::new(files.into_iter().collect());
    let router = Router::new().route(
        "/{name}",
        get(move |AxumPath(name): AxumPath<String>| {
            let map = map.clone();
            async move {
                match map.get(&name) {
                    Some(bytes) => (StatusCode::OK, bytes.clone()),
                    None => (StatusCode::NOT_FOUND, Vec::new()),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock release server");
    let addr = listener.local_addr().expect("mock server addr");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), task)
}

#[tokio::test]
async fn links_install_verifies_sha256_rejects_bad_archives_and_supports_auto_install() {
    let scratch = ScratchDir::new("links-install");
    let base = scratch.path().join("app");
    let work = base.join("workspace");
    let go_dir = scratch.path().join("go-plugins");
    let links_path = scratch.path().join("links.json");
    std::fs::create_dir_all(&go_dir).unwrap();

    let server = start_server(&base, &work, |cfg| {
        cfg.links_file = Some(links_path.clone());
        cfg.go_plugin_dirs = vec![go_dir.clone()];
    })
    .await;
    let mut client = Client::connect(&server).await;

    let initial = client.rpc("environments.links.list", json!({})).await;
    assert!(initial.get("error").is_none(), "{initial}");
    let available = initial["result"]["availablePlugins"].as_array().unwrap();
    assert!(
        available
            .iter()
            .any(|p| p["kind"] == "websocket" && p["installed"] == false),
        "expected uninstalled websocket in availablePlugins: {initial}"
    );

    let unknown = client
        .rpc(
            "environments.links.install",
            json!({ "plugin": "not-a-plugin" }),
        )
        .await;
    assert!(
        unknown.get("error").is_some(),
        "unknown plugin must fail: {unknown}"
    );

    let disallowed_url = client
        .rpc(
            "environments.links.install",
            json!({
                "plugin": "websocket",
                "releaseUrl": "http://example.com/link/websocket/v0.3.0"
            }),
        )
        .await;
    assert!(
        disallowed_url.get("error").is_some(),
        "non-loopback HTTP releaseUrl must be refused: {disallowed_url}"
    );

    let ws_plugin = lookup_official_plugin("websocket").unwrap();
    let ws_archive_name = archive_filename_for_current_host(ws_plugin).unwrap();

    let bad_checksum_archive = build_tar_gz("plugins/go/link-websocket", b"#!/bin/sh\nexit 0\n");
    let (bad_sum_url, bad_sum_task) = spawn_mock_release_server(vec![
        (
            "SHA256SUMS".to_owned(),
            format!("{}  {ws_archive_name}\n", "0".repeat(64)).into_bytes(),
        ),
        (ws_archive_name.clone(), bad_checksum_archive),
    ])
    .await;
    let mismatch = client
        .rpc(
            "environments.links.install",
            json!({ "plugin": "websocket", "releaseUrl": bad_sum_url }),
        )
        .await;
    assert!(
        mismatch["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch error: {mismatch}"
    );
    assert!(!go_dir.join("link-websocket").exists());
    bad_sum_task.abort();

    let wrong_entry_archive = build_tar_gz("wrong/path/link-websocket", b"#!/bin/sh\nexit 0\n");
    let wrong_entry_sha = sha256_hex(&wrong_entry_archive);
    let (wrong_entry_url, wrong_entry_task) = spawn_mock_release_server(vec![
        (
            "SHA256SUMS".to_owned(),
            format!("{wrong_entry_sha}  {ws_archive_name}\n").into_bytes(),
        ),
        (ws_archive_name.clone(), wrong_entry_archive),
    ])
    .await;
    let missing_entry = client
        .rpc(
            "environments.links.install",
            json!({ "plugin": "websocket", "releaseUrl": wrong_entry_url }),
        )
        .await;
    assert!(
        missing_entry["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("missing regular file"),
        "expected missing regular file error: {missing_entry}"
    );
    assert!(!go_dir.join("link-websocket").exists());
    wrong_entry_task.abort();

    let valid_ws_archive = build_tar_gz("plugins/go/link-websocket", b"#!/bin/sh\nexit 0\n");
    let valid_ws_sha = sha256_hex(&valid_ws_archive);
    let ssh_plugin = lookup_official_plugin("ssh").unwrap();
    let ssh_archive_name = archive_filename_for_current_host(ssh_plugin).unwrap();
    let valid_ssh_archive = build_tar_gz("plugins/go/link-ssh", b"#!/bin/sh\nexit 0\n");
    let valid_ssh_sha = sha256_hex(&valid_ssh_archive);
    let (good_url, good_task) = spawn_mock_release_server(vec![
        (
            "SHA256SUMS".to_owned(),
            format!("{valid_ws_sha}  {ws_archive_name}\n{valid_ssh_sha}  {ssh_archive_name}\n")
                .into_bytes(),
        ),
        (ws_archive_name.clone(), valid_ws_archive),
        (ssh_archive_name, valid_ssh_archive),
    ])
    .await;

    let installed = client
        .rpc(
            "environments.links.install",
            json!({ "plugin": "go:link-websocket-dial", "releaseUrl": good_url }),
        )
        .await;
    assert!(installed.get("error").is_none(), "{installed}");
    assert_eq!(installed["result"]["kind"], "websocket");
    assert_eq!(installed["result"]["alreadyInstalled"], false);
    let ws_dest = go_dir.join("link-websocket");
    assert!(ws_dest.is_file());
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&ws_dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    let repeat = client
        .rpc(
            "environments.links.install",
            json!({ "plugin": "websocket" }),
        )
        .await;
    assert!(repeat.get("error").is_none(), "{repeat}");
    assert_eq!(repeat["result"]["alreadyInstalled"], true);

    let updated_ws_archive =
        build_tar_gz("plugins/go/link-websocket", b"#!/bin/sh\necho updated\n");
    let updated_ws_sha = sha256_hex(&updated_ws_archive);
    let (reinstall_url, reinstall_task) = spawn_mock_release_server(vec![
        (
            "SHA256SUMS".to_owned(),
            format!("{updated_ws_sha}  {ws_archive_name}\n").into_bytes(),
        ),
        (ws_archive_name.clone(), updated_ws_archive),
    ])
    .await;
    let forced = client
        .rpc(
            "environments.links.install",
            json!({
                "plugin": "websocket",
                "releaseUrl": reinstall_url,
                "force": true
            }),
        )
        .await;
    assert!(forced.get("error").is_none(), "{forced}");
    assert_eq!(forced["result"]["alreadyInstalled"], false);
    assert_eq!(
        std::fs::read(&ws_dest).unwrap(),
        b"#!/bin/sh\necho updated\n"
    );
    reinstall_task.abort();

    let after_install = client.rpc("environments.links.list", json!({})).await;
    assert!(
        after_install["result"]["availablePlugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["kind"] == "websocket" && p["installed"] == true),
        "websocket must report installed: {after_install}"
    );

    let auto_installed = client
        .rpc(
            "environments.links.set",
            json!({
                "id": "ssh-vps",
                "name": "go:link-ssh-dial",
                "config": { "address": "127.0.0.1:22" },
                "enabled": true,
                "autoInstall": true,
                "releaseUrl": good_url
            }),
        )
        .await;
    assert!(auto_installed.get("error").is_none(), "{auto_installed}");
    assert!(
        go_dir.join("link-ssh").is_file(),
        "autoInstall on environments.links.set must install link-ssh"
    );
    let persisted = read_links_file(&links_path).unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].id, "ssh-vps");

    good_task.abort();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn failed_go_link_startup_reaps_child_and_persist_failure_rolls_back() {
    let scratch = ScratchDir::new("links-hardening");
    let base = scratch.path().join("app");
    let work = base.join("workspace");
    let go_dir = scratch.path().join("go-plugins");
    let links_dir_as_file = scratch.path().join("links-is-a-directory");
    std::fs::create_dir_all(&go_dir).unwrap();

    let server = start_server(&base, &work, |cfg| {
        cfg.links_file = Some(links_dir_as_file.clone());
        cfg.go_plugin_dirs = vec![go_dir.clone()];
    })
    .await;
    std::fs::create_dir_all(&links_dir_as_file).unwrap();
    let mut client = Client::connect(&server).await;

    let persist_err = client
        .rpc(
            "environments.links.set",
            json!({
                "id": "rogue-ws",
                "name": "go:link-websocket-dial",
                "config": { "address": "wss://127.0.0.1:1/rutis" },
                "enabled": true,
                "autoInstall": false
            }),
        )
        .await;
    assert_eq!(
        persist_err["error"]["data"]["appError"], "links_persist_failed",
        "writing to a directory path must fail persistence: {persist_err}"
    );
    let listed = client.rpc("environments.links.list", json!({})).await;
    assert_eq!(
        listed["result"]["links"].as_array().unwrap().len(),
        0,
        "failed persistence must roll back in-memory link rows: {listed}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn shared_env_one_way_mount_and_runtime_exposure_toggle() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("shared-env");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");
    std::fs::create_dir_all(&a_work).unwrap();
    std::fs::create_dir_all(&b_work).unwrap();
    std::fs::write(a_work.join("marker.txt"), "from-laptop-a").unwrap();
    std::fs::write(b_work.join("marker.txt"), "from-workstation-b").unwrap();

    let server_b = start_server(&b_base, &b_work, |_| {}).await;
    let b_unix = server_b.unix_path.clone().unwrap();
    let b_env_sock = dim_app_server::environment::shared::env_bridge_endpoint(&b_unix);
    let mut client_b = Client::connect(&server_b).await;

    let initial_status = client_b
        .rpc("environments.exposure.status", json!({}))
        .await;
    assert!(initial_status.get("error").is_none(), "{initial_status}");
    assert_eq!(initial_status["result"]["available"], true);
    assert_eq!(initial_status["result"]["enabled"], false);
    assert!(
        !b_env_sock.exists(),
        "env-bridge socket must not exist when disabled"
    );

    let helper_path = scratch.path().join("fake-dim-sharing.sh");
    let known_json = json!([{
        "name": "Workstation B",
        "label": "Workstation B",
        "identity": "pin-workstation-b",
        "verified": true,
        "routes": [{ "type": "rcp", "endpoint": "comp-b" }]
    }]);
    let tunnel_json = json!({
        "name": "Workstation B",
        "workingDirectory": b_work.to_string_lossy(),
        "link": "rcp",
        "endpoint": b_unix.to_string_lossy(),
        "identity": "pin-workstation-b",
        "address": "rcp://comp-b"
    });
    let helper_script = format!(
        "#!/bin/sh\nif [ \"$3\" = \"known\" ]; then\n  printf '%s\\n' '{}'\n  exit 0\nfi\nif [ \"$3\" = \"tunnel\" ]; then\n  IFS= read -r _req || true\n  dd if=/dev/zero bs=1024 count=80 2>/dev/null | tr '\\0' 'x' >&2\n  printf '%s\\n' '{}'\n  cat >/dev/null\n  exit 0\nfi\nexit 1\n",
        known_json, tunnel_json
    );
    std::fs::write(&helper_path, helper_script).unwrap();
    std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let server_a = start_server(&a_base, &a_work, |cfg| {
        cfg.sharing_helper = Some(helper_path.clone());
    })
    .await;
    let mut client_a = Client::connect(&server_a).await;

    let refused_while_off = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b" }),
        )
        .await;
    assert!(
        refused_while_off.get("error").is_some(),
        "connecting while target exposure is disabled must fail: {refused_while_off}"
    );

    let enabled_b = client_b
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "workstation-b" }),
        )
        .await;
    assert!(enabled_b.get("error").is_none(), "{enabled_b}");
    assert_eq!(enabled_b["result"]["enabled"], true);
    assert_eq!(enabled_b["result"]["target"], "workstation-b");
    assert!(
        b_env_sock.exists(),
        "env-bridge socket must exist when enabled"
    );
    let mode = std::fs::metadata(&b_env_sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let enabled_a = client_a
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "laptop-a" }),
        )
        .await;
    assert!(enabled_a.get("error").is_none(), "{enabled_a}");
    assert_eq!(enabled_a["result"]["enabled"], true);

    let peers = client_a.rpc("environments.shared.peers", json!({})).await;
    assert!(peers.get("error").is_none(), "{peers}");
    assert_eq!(peers["result"]["available"], true);
    assert_eq!(peers["result"]["peers"][0]["label"], "Workstation B");
    assert_eq!(
        peers["result"]["peers"][0]["routes"][0]["address"],
        "rcp://comp-b"
    );

    let connected = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b", "identity": "pin-workstation-b" }),
        )
        .await;
    assert!(connected.get("error").is_none(), "{connected}");
    assert_eq!(connected["result"]["target"], "workstation-b");
    assert_eq!(connected["result"]["linkType"], "rcp");

    let links_a = client_a.rpc("environments.links.list", json!({})).await;
    assert_eq!(
        links_a["result"]["links"].as_array().unwrap().len(),
        0,
        "Tier 1 paired mounts must not appear in Tier 3 environments.links.list: {links_a}"
    );

    let envs_a = server_a.service::<ExecutionEnvironments>().unwrap();
    let envs_b = server_b.service::<ExecutionEnvironments>().unwrap();
    let target_b = MountTarget::remote("workstation-b").unwrap();
    let target_a = MountTarget::remote("laptop-a").unwrap();

    let read_remote: ReadReply = envs_a
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": b_work.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("server A reads server B over one-way shared bridge");
    assert_eq!(
        String::from_utf8(read_remote.data.unwrap().decode().unwrap()).unwrap(),
        "from-workstation-b"
    );

    let read_local: ReadReply = envs_a
        .call(
            &MountTarget::Local,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": a_work.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("server A local stays intact");
    assert_eq!(
        String::from_utf8(read_local.data.unwrap().decode().unwrap()).unwrap(),
        "from-laptop-a"
    );

    assert!(
        !envs_b.is_online(&target_a),
        "strict one-way bridge must never expose controller A to host B"
    );

    let status_b_connected = client_b
        .rpc("environments.exposure.status", json!({}))
        .await;
    assert_eq!(status_b_connected["result"]["activeConnections"], 1);

    let collision = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b" }),
        )
        .await;
    assert_eq!(
        collision["error"]["data"]["appError"], "shared_env_exists",
        "duplicate mount without alias must fail: {collision}"
    );

    let aliased = client_a
        .rpc(
            "environments.shared.connect",
            json!({
                "address": "rcp://comp-b",
                "target": "workstation-alias",
                "identity": "pin-workstation-b"
            }),
        )
        .await;
    assert!(aliased.get("error").is_none(), "{aliased}");
    assert_eq!(aliased["result"]["target"], "workstation-alias");
    assert_eq!(aliased["result"]["remoteTarget"], "workstation-b");
    let alias_target = MountTarget::remote("workstation-alias").unwrap();
    assert!(envs_a.is_online(&alias_target));

    let disconnected_alias = client_a
        .rpc(
            "environments.shared.disconnect",
            json!({ "target": "workstation-alias" }),
        )
        .await;
    assert!(
        disconnected_alias.get("error").is_none(),
        "{disconnected_alias}"
    );
    assert_eq!(disconnected_alias["result"]["disconnected"], true);
    envs_a
        .wait_removed(&alias_target, WAIT_TIMEOUT)
        .await
        .expect("aliased shared environment unmounted on disconnect");
    assert!(
        envs_a.is_online(&target_b),
        "disconnecting alias must leave primary mount intact"
    );

    let exposure_file =
        dim_app_server::environment::shared::default_exposure_file(&b_base.join("native"));
    std::fs::remove_file(&exposure_file).unwrap();
    std::fs::create_dir_all(&exposure_file).unwrap();
    let disable_persist_err = client_b
        .rpc("environments.exposure.set", json!({ "enabled": false }))
        .await;
    assert_eq!(
        disable_persist_err["error"]["data"]["appError"], "exposure_persist_failed",
        "failed disable persistence must error before stopping runtime: {disable_persist_err}"
    );
    let still_enabled_b = client_b
        .rpc("environments.exposure.status", json!({}))
        .await;
    assert_eq!(still_enabled_b["result"]["enabled"], true);
    assert!(
        b_env_sock.exists(),
        "failed disable persistence must keep env-bridge socket active"
    );
    std::fs::remove_dir(&exposure_file).unwrap();

    let disabled_b = client_b
        .rpc("environments.exposure.set", json!({ "enabled": false }))
        .await;
    assert!(disabled_b.get("error").is_none(), "{disabled_b}");
    assert_eq!(disabled_b["result"]["enabled"], false);
    assert_eq!(disabled_b["result"]["activeConnections"], 0);
    assert!(
        !b_env_sock.exists(),
        "disabling exposure must remove env-bridge socket"
    );

    envs_a
        .wait_removed(&target_b, WAIT_TIMEOUT)
        .await
        .expect("disabling host exposure must immediately unmount on controller A");

    let reenabled_b = client_b
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "workstation-b" }),
        )
        .await;
    assert!(reenabled_b.get("error").is_none(), "{reenabled_b}");

    drop(client_b);
    server_b.shutdown();
    server_b.join().await.unwrap();

    let restarted_b = start_server(&b_base, &b_work, |_| {}).await;
    let mut client_b2 = Client::connect(&restarted_b).await;
    let persisted_status = client_b2
        .rpc("environments.exposure.status", json!({}))
        .await;
    assert_eq!(persisted_status["result"]["enabled"], true);
    assert_eq!(persisted_status["result"]["target"], "workstation-b");
    assert!(
        dim_app_server::environment::shared::env_bridge_endpoint(
            restarted_b.unix_path.as_ref().unwrap()
        )
        .exists(),
        "restarted server must re-bind env-bridge socket from persisted exposure config"
    );

    drop(client_a);
    drop(client_b2);
    server_a.shutdown();
    restarted_b.shutdown();
    server_a.join().await.unwrap();
    restarted_b.join().await.unwrap();
}

fn last_user_text(request: &ModelRequest) -> Option<String> {
    let message = EchoModel::last_message(request)?;
    if message.role != Role::User {
        return None;
    }
    match &message.content {
        MessageContent::Text(text) => Some(text.clone()),
        MessageContent::Parts(parts) => Some(
            parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

#[derive(Default)]
struct PeerScriptedState {
    prompts: std::sync::Mutex<Vec<String>>,
    block_started: tokio::sync::Notify,
    block_release: tokio::sync::Notify,
    block_cancelled: std::sync::atomic::AtomicBool,
}

struct PeerScriptedModel {
    state: Arc<PeerScriptedState>,
}

impl PeerScriptedModel {
    fn new(state: Arc<PeerScriptedState>) -> Self {
        Self { state }
    }
}

impl ModelDriver for PeerScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let state = self.state.clone();
        Box::pin(async move {
            let prompt = last_user_text(&request).unwrap_or_default();
            state.prompts.lock().unwrap().push(prompt.clone());
            let reply = if prompt.contains("block-on-peer-b") {
                state.block_started.notify_waiters();
                let released = tokio::select! {
                    _ = cancel.cancelled() => {
                        state.block_cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                        return Err(HostError::Cancelled("peer turn cancelled".into()));
                    }
                    _ = state.block_release.notified() => true,
                };
                assert!(released);
                "peer-b-released-after-block"
            } else if prompt.contains("follow-up-check") {
                "peer-b-followup: received follow-up on workstation-b"
            } else {
                "peer-b-reply: handled on workstation-b"
            };
            let message_id = format!("peer-{}", uuid::Uuid::new_v4());
            let chunks = vec![
                Ok(ModelChunk::MessageStart {
                    message_id: message_id.clone(),
                }),
                Ok(ModelChunk::Text(reply.into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::EndTurn,
                }),
            ];
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

async fn wait_member_namespace(
    members: &CollaborationMembers,
    namespace: &str,
    expected_present: bool,
) {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let present = members.registered().iter().any(|entry| entry == namespace);
        if present == expected_present {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for namespace {namespace:?} present={expected_present}; registered={:?}",
            members.registered()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn submit_agent_tool(client: &mut Client, session_id: &str, input: Value) {
    let reply = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "text": format!("tool:agent {input}"),
                "mode": "queue",
            }),
        )
        .await;
    assert!(
        reply.get("error").is_none(),
        "session.submit failed: {reply}"
    );
    let idle = client
        .rpc(
            "session.idle",
            json!({ "sessionId": session_id, "branchId": "main" }),
        )
        .await;
    assert!(idle.get("error").is_none(), "session.idle failed: {idle}");
}

async fn leader_events(session: &RuntimeSession) -> Vec<Arc<AgentEvent>> {
    chain_events(session, "main", ..).await.unwrap()
}

fn tool_result_texts(events: &[Arc<AgentEvent>]) -> Vec<(bool, String)> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results.clone()),
            _ => None,
        })
        .flatten()
        .map(|entry| match entry.result.content {
            ToolContent::Text(text) => (entry.result.is_error == Some(true), text),
            other => panic!("unexpected tool content: {other:?}"),
        })
        .collect()
}

async fn wait_collaboration_result(
    session: &RuntimeSession,
    op_event_id: &str,
) -> (String, String, CollaborationOutcome, String) {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let events = leader_events(session).await;
        for event in &events {
            if let EventKind::CollaborationResult(data) = &event.kind
                && data.request_event_id == op_event_id
            {
                return (
                    event.id.clone(),
                    data.session_id.clone(),
                    data.outcome.clone(),
                    data.text.clone(),
                );
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for CollaborationResult for op {op_event_id}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn last_collaboration_request_op(events: &[Arc<AgentEvent>]) -> String {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationRequest(_) => Some(event.id.clone()),
            _ => None,
        })
        .expect("expected CollaborationRequest event")
}

#[tokio::test]
async fn cross_app_server_members_over_rutis_bridge_link_and_recursion_guard() {
    let scratch = ScratchDir::new("remote-members-tier3");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");

    let peer_state = Arc::new(PeerScriptedState::default());
    let server_b = start_server_with_model(
        &b_base,
        &b_work,
        Arc::new(PeerScriptedModel::new(peer_state.clone())),
        |cfg| {
            cfg.peer_id = Some("app-b".into());
            cfg.expose_env = Some("peer-b".into());
            cfg.session_defaults.skills = Some(Vec::new());
        },
    )
    .await;
    let members_b = server_b
        .service::<CollaborationMembers>()
        .expect("server B CollaborationMembers");
    assert!(
        members_b.registered().is_empty(),
        "host B must never mount its own locally exposed collaborationMember service: {:?}",
        members_b.registered()
    );
    let mut client_b =
        Client::connect_with_features(&server_b, &["session.host_config.skills"]).await;
    let skilled = client_b
        .rpc(
            "agent.create",
            json!({"profile":{"name":"skilled","description":"Uses docs","skills":["docs-style"]}}),
        )
        .await;
    assert!(
        skilled.get("error").is_none(),
        "create skilled agent: {skilled}"
    );
    let skilled_agent_id = skilled["result"]["agentId"].as_str().unwrap().to_owned();
    let skilled_detail = client_b
        .rpc("agent.get", json!({"agentId": skilled_agent_id}))
        .await;
    assert_eq!(
        skilled_detail["result"]["profile"]["skills"],
        json!(["docs-style"]),
        "{skilled_detail}"
    );

    let server_a = start_server_with_model(&a_base, &a_work, Arc::new(EchoModel), |cfg| {
        cfg.peer_id = Some("app-a".into());
    })
    .await;
    let members_a = server_a
        .service::<CollaborationMembers>()
        .expect("server A CollaborationMembers");
    assert!(members_a.registered().is_empty());

    let (ch_a, ch_b) = memory::pair();
    let session_b_fiber = server_b.root().plugin(Session::new(ch_b));
    let session_a_fiber = server_a.root().plugin(Session::new(ch_a));
    wait_fiber_active(&session_b_fiber).await;
    wait_fiber_active(&session_a_fiber).await;

    wait_member_namespace(&members_a, "external-agent:peer-b", true).await;
    assert!(
        members_b.registered().is_empty(),
        "server B must remain clean when server A does not expose itself"
    );

    let mut client_a = Client::connect(&server_a).await;
    let created = client_a
        .rpc(
            "session.create",
            json!({
                "cwd": a_work.to_string_lossy(),
                "tools": ["agent"],
                "permissionPolicy": { "allowedTools": ["agent"] },
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "create session: {created}");
    let leader_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let leader_session = server_a.agent().unwrap().get_session(&leader_id).unwrap();

    let catalog: Value = call_service::<Value>(
        server_a.root(),
        "collaborationMember@peer-b",
        "call",
        (MemberCall::Catalog {
            leader_session_id: leader_id.clone(),
        },),
    )
    .await
    .expect("server B catalog reply");
    #[allow(dead_code, reason = "the mirror only has to decode the reply")]
    #[derive(serde::Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
    enum OldReply {
        Catalog { agents: Vec<OldEntry> },
    }
    #[allow(dead_code, reason = "the mirror only has to decode the reply")]
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct OldEntry {
        agent_id: String,
        name: String,
        description: String,
        profile: OldProfile,
    }
    #[allow(dead_code, reason = "the mirror only has to decode the reply")]
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct OldProfile {
        name: String,
        description: String,
        #[serde(default)]
        system_prompt: String,
        #[serde(default)]
        tools: Option<Vec<String>>,
        #[serde(default)]
        model: Option<dim_agent_types::ModelId>,
    }
    assert!(
        catalog["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["profile"].get("skills").is_none()),
        "{catalog}"
    );
    let agents = match serde_json::from_value::<OldReply>(catalog)
        .expect("an alpha.39 decoder reads server B's catalog")
    {
        OldReply::Catalog { agents } => agents,
    };
    assert_eq!(agents.len(), 2);
    assert!(agents.iter().any(|entry| entry.name == "default"));
    assert!(agents.iter().any(|entry| entry.name == "skilled"));

    submit_agent_tool(&mut client_a, &leader_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader_session).await;
    let (is_err, list_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(list) failed: {list_text}");
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    let remote_agents: Vec<&Value> = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| {
            entry["agentId"]
                .as_str()
                .is_some_and(|id| id.starts_with("external-agent:peer-b:"))
        })
        .collect();
    let remote_default_id = remote_agents
        .iter()
        .find(|entry| entry["name"].as_str() == Some("default"))
        .and_then(|entry| entry["agentId"].as_str())
        .unwrap_or_else(|| panic!("missing remote default agent in list: {list_json}"))
        .to_owned();
    let remote_skilled_id = remote_agents
        .iter()
        .find(|entry| entry["name"].as_str() == Some("skilled"))
        .and_then(|entry| entry["agentId"].as_str())
        .unwrap_or_else(|| panic!("missing remote skilled agent in list: {list_json}"))
        .to_owned();
    assert_eq!(
        remote_skilled_id,
        format!("external-agent:peer-b:{skilled_agent_id}")
    );
    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({"action":"inspect","agentId":remote_skilled_id.clone()}),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, inspect_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(inspect) failed: {inspect_text}");
    let inspect: Value = serde_json::from_str(&inspect_text).unwrap();
    assert!(inspect["profile"].get("skills").is_none(), "{inspect}");
    let _: OldProfile = serde_json::from_value(inspect["profile"].clone())
        .expect("an alpha.39 decoder reads the remote profile");

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": remote_default_id,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, req_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(request) failed: {req_text}");
    let op_id = last_collaboration_request_op(&events);

    let (result_id, remote_session_id, outcome, report_text) =
        wait_collaboration_result(&leader_session, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);
    assert!(
        report_text.contains("peer-b-reply: handled on workstation-b"),
        "unexpected report text: {report_text}"
    );

    let remote_session = server_b
        .agent()
        .unwrap()
        .get_session(&remote_session_id)
        .expect("remote session created on server B");
    assert_eq!(
        remote_session.config().collaboration_role,
        CollaborationRole::Member,
        "remote member on B must run as Member to prevent cross-server delegation recursion"
    );
    assert!(
        !remote_session.config().interactive,
        "remote member on B must run non-interactively (fail-closed approvals)"
    );
    assert_eq!(
        remote_session.config().skills,
        Some(Vec::new()),
        "the remote member takes the host's empty Skill default"
    );

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({ "action": "result", "resultId": result_id }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, readback) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(result) failed: {readback}");
    assert!(
        readback.contains("peer-b-reply: handled on workstation-b"),
        "agent(result) did not return remote report from A's local timeline: {readback}"
    );

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": remote_skilled_id,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, req_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(request) failed: {req_text}");
    let op_id = last_collaboration_request_op(&events);
    let (_, skilled_session_id, outcome, _) =
        wait_collaboration_result(&leader_session, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);
    let started: Value = serde_json::from_str(&req_text).unwrap();
    assert_eq!(
        started["sessionId"].as_str(),
        Some(skilled_session_id.as_str()),
        "{started}"
    );
    assert_eq!(
        started["agentId"].as_str(),
        Some(format!("external-agent:peer-b:{skilled_agent_id}").as_str()),
        "{started}"
    );
    let skilled_config = client_b
        .rpc(
            "session.host_config.get",
            json!({"sessionId": skilled_session_id}),
        )
        .await;
    assert!(skilled_config.get("error").is_none(), "{skilled_config}");
    assert_eq!(
        skilled_config["result"]["skills"],
        json!(["docs-style"]),
        "the remote member takes exactly the creating Agent's selection: {skilled_config}"
    );

    let _ = session_a_fiber.dispose().await;
    let _ = session_b_fiber.dispose().await;
    wait_member_namespace(&members_a, "external-agent:peer-b", false).await;

    drop(client_a);
    drop(client_b);
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[tokio::test]
async fn cross_app_server_members_over_shared_bridge_full_lifecycle() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("remote-members-tier1");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");

    let peer_state = Arc::new(PeerScriptedState::default());
    let server_b = start_server_with_model(
        &b_base,
        &b_work,
        Arc::new(PeerScriptedModel::new(peer_state.clone())),
        |_| {},
    )
    .await;
    let b_unix = server_b.unix_path.clone().unwrap();
    let mut client_b = Client::connect(&server_b).await;

    let helper_path = scratch.path().join("fake-dim-sharing.sh");
    let known_json = json!([{
        "name": "Workstation B",
        "label": "Workstation B",
        "identity": "pin-workstation-b",
        "verified": true,
        "routes": [{ "type": "rcp", "endpoint": "comp-b" }]
    }]);
    let tunnel_json = json!({
        "name": "Workstation B",
        "workingDirectory": b_work.to_string_lossy(),
        "link": "rcp",
        "endpoint": b_unix.to_string_lossy(),
        "identity": "pin-workstation-b",
        "address": "rcp://comp-b"
    });
    let helper_script = format!(
        "#!/bin/sh\nif [ \"$3\" = \"known\" ]; then\n  printf '%s\\n' '{}'\n  exit 0\nfi\nif [ \"$3\" = \"tunnel\" ]; then\n  IFS= read -r _req || true\n  printf '%s\\n' '{}'\n  cat >/dev/null\n  exit 0\nfi\nexit 1\n",
        known_json, tunnel_json
    );
    std::fs::write(&helper_path, helper_script).unwrap();
    std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let server_a = start_server_with_model(&a_base, &a_work, Arc::new(EchoModel), |cfg| {
        cfg.sharing_helper = Some(helper_path.clone());
    })
    .await;
    let mut client_a = Client::connect(&server_a).await;

    let enabled_b = client_b
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "workstation-b" }),
        )
        .await;
    assert!(enabled_b.get("error").is_none(), "{enabled_b}");

    let enabled_a = client_a
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "laptop-a" }),
        )
        .await;
    assert!(enabled_a.get("error").is_none(), "{enabled_a}");

    let members_a = server_a.service::<CollaborationMembers>().unwrap();
    let members_b = server_b.service::<CollaborationMembers>().unwrap();
    assert!(
        members_a.registered().is_empty() && members_b.registered().is_empty(),
        "local exposure must never self-mount into CollaborationMembers"
    );

    let connected = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b", "identity": "pin-workstation-b" }),
        )
        .await;
    assert!(connected.get("error").is_none(), "{connected}");
    let aliased = client_a
        .rpc(
            "environments.shared.connect",
            json!({
                "address": "rcp://comp-b",
                "target": "workstation-alias",
                "identity": "pin-workstation-b"
            }),
        )
        .await;
    assert!(aliased.get("error").is_none(), "{aliased}");

    wait_member_namespace(&members_a, "external-agent:workstation-b", true).await;
    wait_member_namespace(&members_a, "external-agent:workstation-alias", true).await;
    assert!(
        members_b.registered().is_empty(),
        "one-way shared bridge must not expose controller A to host B"
    );

    let created = client_a
        .rpc(
            "session.create",
            json!({
                "cwd": a_work.to_string_lossy(),
                "tools": ["agent"],
                "permissionPolicy": { "allowedTools": ["agent"] },
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let leader_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let leader_session = server_a.agent().unwrap().get_session(&leader_id).unwrap();

    submit_agent_tool(&mut client_a, &leader_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader_session).await;
    let (is_err, list_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "{list_text}");
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    let primary_agent = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|entry| {
            let id = entry["agentId"].as_str()?;
            id.starts_with("external-agent:workstation-b:")
                .then(|| id.to_owned())
        })
        .unwrap_or_else(|| panic!("missing workstation-b agent: {list_json}"));
    let alias_agent = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|entry| {
            let id = entry["agentId"].as_str()?;
            id.starts_with("external-agent:workstation-alias:")
                .then(|| id.to_owned())
        })
        .unwrap_or_else(|| panic!("missing workstation-alias agent: {list_json}"));

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({ "action": "inspect", "agentId": alias_agent }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, inspect_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(inspect) failed: {inspect_text}");
    let inspect_json: Value = serde_json::from_str(&inspect_text).unwrap();
    assert_eq!(inspect_json["agentId"], alias_agent);

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": alias_agent,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let op_id = last_collaboration_request_op(&events);
    let (_, remote_sid, outcome, text) = wait_collaboration_result(&leader_session, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);
    assert!(
        text.contains("peer-b-reply: handled on workstation-b"),
        "{text}"
    );

    submit_agent_tool(&mut client_a, &leader_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader_session).await;
    let (is_err, list_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "{list_text}");
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    assert!(
        list_json["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| {
                p["agentId"] == alias_agent && p["sessionId"] == remote_sid && p["status"] == "idle"
            }),
        "remote participant missing from list: {list_json}"
    );

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "read",
            "agentId": alias_agent,
            "sessionId": remote_sid,
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, read_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(read) failed: {read_text}");
    assert!(
        read_text.contains("analyze-workstation") && read_text.contains("completed"),
        "agent(read) did not return remote narrative turn index: {read_text}"
    );
    let remote_turn_id = read_text
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let _time = parts.next()?;
            let id = parts.next()?;
            let label = parts.next()?;
            (label == "turn:").then(|| id.to_owned())
        })
        .unwrap_or_else(|| panic!("expected turn id in narrative index: {read_text}"));
    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "read",
            "agentId": alias_agent,
            "sessionId": remote_sid,
            "open": remote_turn_id,
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, open_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(read open) failed: {open_text}");
    assert!(
        open_text.contains("peer-b-reply: handled on workstation-b"),
        "agent(read open) did not return remote turn body: {open_text}"
    );

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "message",
            "agentId": alias_agent,
            "sessionId": remote_sid,
            "content": "extra context from leader",
            "mode": "append",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, msg_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(message) failed: {msg_text}");

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": alias_agent,
            "sessionId": remote_sid,
            "prompt": "follow-up-check",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let op_id = last_collaboration_request_op(&events);
    let (_, reused_sid, outcome, text) = wait_collaboration_result(&leader_session, &op_id).await;
    assert_eq!(reused_sid, remote_sid);
    assert_eq!(outcome, CollaborationOutcome::Completed);
    assert!(
        text.contains("peer-b-followup: received follow-up on workstation-b"),
        "{text}"
    );

    let cancel_started = peer_state.block_started.notified();
    tokio::pin!(cancel_started);
    cancel_started.as_mut().enable();
    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": alias_agent,
            "sessionId": remote_sid,
            "prompt": "block-on-peer-b",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let cancel_op_id = last_collaboration_request_op(&events);
    tokio::time::timeout(WAIT_TIMEOUT, cancel_started)
        .await
        .expect("peer B started blocking turn for cancel test");

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "cancel",
            "agentId": alias_agent,
            "sessionId": remote_sid,
        }),
    )
    .await;
    let (_, _, cancel_outcome, _) = wait_collaboration_result(&leader_session, &cancel_op_id).await;
    assert!(
        matches!(cancel_outcome, CollaborationOutcome::Cancelled { .. }),
        "expected Cancelled outcome, got {cancel_outcome:?}"
    );
    assert!(
        peer_state
            .block_cancelled
            .load(std::sync::atomic::Ordering::SeqCst),
        "cancel on A must stop the running model turn on B"
    );

    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "close",
            "agentId": alias_agent,
            "sessionId": remote_sid,
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let (is_err, close_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(close) failed: {close_text}");
    assert!(
        server_b.agent().unwrap().get_session(&remote_sid).is_none(),
        "agent(close) must close active remote session on B"
    );

    peer_state
        .block_cancelled
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let disconnect_started = peer_state.block_started.notified();
    tokio::pin!(disconnect_started);
    disconnect_started.as_mut().enable();
    submit_agent_tool(
        &mut client_a,
        &leader_id,
        json!({
            "action": "request",
            "agentId": primary_agent,
            "prompt": "block-on-peer-b",
        }),
    )
    .await;
    let events = leader_events(&leader_session).await;
    let disconnect_op_id = last_collaboration_request_op(&events);
    tokio::time::timeout(WAIT_TIMEOUT, disconnect_started)
        .await
        .expect("peer B started blocking turn for disconnect test");

    let disabled_b = client_b
        .rpc("environments.exposure.set", json!({ "enabled": false }))
        .await;
    assert!(disabled_b.get("error").is_none(), "{disabled_b}");

    wait_member_namespace(&members_a, "external-agent:workstation-b", false).await;
    wait_member_namespace(&members_a, "external-agent:workstation-alias", false).await;

    let (_, surviving_sid, disconnect_outcome, _) =
        wait_collaboration_result(&leader_session, &disconnect_op_id).await;
    assert!(
        matches!(disconnect_outcome, CollaborationOutcome::Failed { .. }),
        "disconnect mid-turn must settle A's request as Failed, got {disconnect_outcome:?}"
    );
    assert!(
        !peer_state
            .block_cancelled
            .load(std::sync::atomic::Ordering::SeqCst),
        "disconnecting link must not forcibly kill peer B's running turn"
    );
    peer_state.block_release.notify_waiters();
    let surviving_session = server_b
        .agent()
        .unwrap()
        .get_session(&surviving_sid)
        .expect("peer B session survives disconnect");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let b_events = leader_events(&surviving_session).await;
        if b_events.iter().any(|event| {
            matches!(&event.kind, EventKind::Text(data) if data.delta.contains("peer-b-released-after-block"))
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for peer B surviving turn to finish"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    drop(client_a);
    drop(client_b);
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[tokio::test]
async fn cross_app_server_members_enforce_peer_isolation_and_leader_close_cancel() {
    let scratch = ScratchDir::new("remote-members-isolation");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");

    let peer_state = Arc::new(PeerScriptedState::default());
    let server_b = start_server_with_model(
        &b_base,
        &b_work,
        Arc::new(PeerScriptedModel::new(peer_state.clone())),
        |cfg| {
            cfg.peer_id = Some("app-b".into());
            cfg.expose_env = Some("peer-b".into());
        },
    )
    .await;
    let server_a = start_server_with_model(&a_base, &a_work, Arc::new(EchoModel), |cfg| {
        cfg.peer_id = Some("app-a".into());
    })
    .await;

    let (ch_a, ch_b) = memory::pair();
    let session_b_fiber = server_b.root().plugin(Session::new(ch_b));
    let session_a_fiber = server_a.root().plugin(Session::new(ch_a));
    wait_fiber_active(&session_b_fiber).await;
    wait_fiber_active(&session_a_fiber).await;

    let members_a = server_a.service::<CollaborationMembers>().unwrap();
    wait_member_namespace(&members_a, "external-agent:peer-b", true).await;

    let mut client_b = Client::connect(&server_b).await;
    let b_interactive = client_b
        .rpc(
            "session.create",
            json!({
                "cwd": b_work.to_string_lossy(),
                "tools": ["agent"],
                "permissionPolicy": { "allowedTools": ["agent"] },
            }),
        )
        .await;
    assert!(b_interactive.get("error").is_none(), "{b_interactive}");
    let b_interactive_id = b_interactive["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut client_a = Client::connect(&server_a).await;
    let create_leader = |work: &Path| {
        json!({
            "cwd": work.to_string_lossy(),
            "tools": ["agent"],
            "permissionPolicy": { "allowedTools": ["agent"] },
        })
    };
    let leader1_created = client_a.rpc("session.create", create_leader(&a_work)).await;
    let leader1_id = leader1_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader1 = server_a.agent().unwrap().get_session(&leader1_id).unwrap();

    let leader2_created = client_a.rpc("session.create", create_leader(&a_work)).await;
    let leader2_id = leader2_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader2 = server_a.agent().unwrap().get_session(&leader2_id).unwrap();

    submit_agent_tool(&mut client_a, &leader1_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader1).await;
    let (_, list_text) = tool_result_texts(&events).pop().unwrap();
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    let remote_agent_id = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|entry| {
            let id = entry["agentId"].as_str()?;
            id.starts_with("external-agent:peer-b:")
                .then(|| id.to_owned())
        })
        .unwrap();

    for action in [
        json!({ "action": "read", "agentId": remote_agent_id, "sessionId": b_interactive_id }),
        json!({ "action": "message", "agentId": remote_agent_id, "sessionId": b_interactive_id, "content": "intrude" }),
        json!({ "action": "cancel", "agentId": remote_agent_id, "sessionId": b_interactive_id }),
        json!({ "action": "close", "agentId": remote_agent_id, "sessionId": b_interactive_id }),
        json!({ "action": "request", "agentId": remote_agent_id, "sessionId": b_interactive_id, "prompt": "hijack" }),
        json!({ "action": "cancel", "agentId": remote_agent_id, "sessionId": "nonexistent-remote-sid" }),
        json!({ "action": "close", "agentId": remote_agent_id, "sessionId": "nonexistent-remote-sid" }),
    ] {
        submit_agent_tool(&mut client_a, &leader1_id, action.clone()).await;
        let events = leader_events(&leader1).await;
        let (is_err, text) = tool_result_texts(&events).pop().unwrap();
        assert!(
            is_err && text.contains("team_member_not_found"),
            "expected team_member_not_found refusal for {action}, got err={is_err} text={text}"
        );
    }
    assert!(
        server_b
            .agent()
            .unwrap()
            .get_session(&b_interactive_id)
            .is_some(),
        "peer B interactive leader session must remain untouched and alive"
    );

    submit_agent_tool(
        &mut client_a,
        &leader1_id,
        json!({
            "action": "request",
            "agentId": remote_agent_id,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader1).await;
    let op_id = last_collaboration_request_op(&events);
    let (_, member_sid, outcome, _) = wait_collaboration_result(&leader1, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);

    for action in [
        json!({ "action": "read", "agentId": remote_agent_id, "sessionId": member_sid }),
        json!({ "action": "message", "agentId": remote_agent_id, "sessionId": member_sid, "content": "cross-leader" }),
        json!({ "action": "cancel", "agentId": remote_agent_id, "sessionId": member_sid }),
        json!({ "action": "close", "agentId": remote_agent_id, "sessionId": member_sid }),
    ] {
        submit_agent_tool(&mut client_a, &leader2_id, action.clone()).await;
        let events = leader_events(&leader2).await;
        let (is_err, text) = tool_result_texts(&events).pop().unwrap();
        assert!(
            is_err && text.contains("team_member_not_found"),
            "second leader must not access first leader's remote member for {action}, got err={is_err} text={text}"
        );
    }

    let started = peer_state.block_started.notified();
    tokio::pin!(started);
    started.as_mut().enable();
    submit_agent_tool(
        &mut client_a,
        &leader2_id,
        json!({
            "action": "request",
            "agentId": remote_agent_id,
            "prompt": "block-on-peer-b",
        }),
    )
    .await;
    tokio::time::timeout(WAIT_TIMEOUT, started)
        .await
        .expect("peer B started blocking turn");

    let closed = client_a
        .rpc("session.close", json!({ "sessionId": leader2_id }))
        .await;
    assert!(closed.get("error").is_none(), "close leader2: {closed}");

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !peer_state
        .block_cancelled
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "closing leader2 must cancel in-flight remote turn on peer B"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = session_a_fiber.dispose().await;
    let _ = session_b_fiber.dispose().await;
    drop(client_a);
    drop(client_b);
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[tokio::test]
async fn cross_app_server_members_preserve_ownership_across_exposure_replacement() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("remote-members-reexpose");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");

    let peer_state = Arc::new(PeerScriptedState::default());
    let server_b = start_server_with_model(
        &b_base,
        &b_work,
        Arc::new(PeerScriptedModel::new(peer_state.clone())),
        |_| {},
    )
    .await;
    let b_unix = server_b.unix_path.clone().unwrap();
    let mut client_b = Client::connect(&server_b).await;

    let helper_path = scratch.path().join("fake-dim-sharing.sh");
    let known_json = json!([{
        "name": "Workstation B",
        "label": "Workstation B",
        "identity": "pin-workstation-b",
        "verified": true,
        "routes": [{ "type": "rcp", "endpoint": "comp-b" }]
    }]);
    let tunnel_json = json!({
        "name": "Workstation B",
        "workingDirectory": b_work.to_string_lossy(),
        "link": "rcp",
        "endpoint": b_unix.to_string_lossy(),
        "identity": "pin-workstation-b",
        "address": "rcp://comp-b"
    });
    let helper_script = format!(
        "#!/bin/sh\nif [ \"$3\" = \"known\" ]; then\n  printf '%s\\n' '{}'\n  exit 0\nfi\nif [ \"$3\" = \"tunnel\" ]; then\n  IFS= read -r _req || true\n  printf '%s\\n' '{}'\n  cat >/dev/null\n  exit 0\nfi\nexit 1\n",
        known_json, tunnel_json
    );
    std::fs::write(&helper_path, helper_script).unwrap();
    std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let server_a = start_server_with_model(&a_base, &a_work, Arc::new(EchoModel), |cfg| {
        cfg.sharing_helper = Some(helper_path.clone());
    })
    .await;
    let mut client_a = Client::connect(&server_a).await;
    let members_a = server_a.service::<CollaborationMembers>().unwrap();

    let enabled = client_b
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "workstation-b" }),
        )
        .await;
    assert!(enabled.get("error").is_none(), "{enabled}");
    let connected = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b", "identity": "pin-workstation-b" }),
        )
        .await;
    assert!(connected.get("error").is_none(), "{connected}");
    wait_member_namespace(&members_a, "external-agent:workstation-b", true).await;

    let create_leader = json!({
        "cwd": a_work.to_string_lossy(),
        "tools": ["agent"],
        "permissionPolicy": { "allowedTools": ["agent"] },
    });
    let leader1_id =
        client_a.rpc("session.create", create_leader.clone()).await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
    let leader1 = server_a.agent().unwrap().get_session(&leader1_id).unwrap();
    let leader2_id = client_a.rpc("session.create", create_leader).await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader2 = server_a.agent().unwrap().get_session(&leader2_id).unwrap();

    submit_agent_tool(&mut client_a, &leader1_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader1).await;
    let (_, list_text) = tool_result_texts(&events).pop().unwrap();
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    let remote_agent_id = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|entry| {
            let id = entry["agentId"].as_str()?;
            id.starts_with("external-agent:workstation-b:")
                .then(|| id.to_owned())
        })
        .unwrap();
    let bare_agent_id = remote_agent_id
        .strip_prefix("external-agent:workstation-b:")
        .unwrap()
        .to_owned();

    submit_agent_tool(
        &mut client_a,
        &leader1_id,
        json!({
            "action": "request",
            "agentId": remote_agent_id,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader1).await;
    let op_id = last_collaboration_request_op(&events);
    let (_, member_sid, outcome, _) = wait_collaboration_result(&leader1, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);

    let disabled = client_b
        .rpc("environments.exposure.set", json!({ "enabled": false }))
        .await;
    assert!(disabled.get("error").is_none(), "{disabled}");
    wait_member_namespace(&members_a, "external-agent:workstation-b", false).await;
    assert!(
        server_b.agent().unwrap().get_session(&member_sid).is_some(),
        "peer member session must survive exposure disable"
    );

    let reenabled = client_b
        .rpc(
            "environments.exposure.set",
            json!({ "enabled": true, "target": "workstation-b" }),
        )
        .await;
    assert!(reenabled.get("error").is_none(), "{reenabled}");
    let reconnected = client_a
        .rpc(
            "environments.shared.connect",
            json!({ "address": "rcp://comp-b", "identity": "pin-workstation-b" }),
        )
        .await;
    assert!(reconnected.get("error").is_none(), "{reconnected}");
    wait_member_namespace(&members_a, "external-agent:workstation-b", true).await;

    submit_agent_tool(&mut client_a, &leader1_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader1).await;
    let (is_err, list_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(list) after re-enable failed: {list_text}");
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    assert!(
        list_json["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| { p["agentId"] == remote_agent_id && p["sessionId"] == member_sid }),
        "original leader must keep member listing after exposure replacement: {list_json}"
    );

    submit_agent_tool(
        &mut client_a,
        &leader1_id,
        json!({
            "action": "read",
            "agentId": remote_agent_id,
            "sessionId": member_sid,
        }),
    )
    .await;
    let events = leader_events(&leader1).await;
    let (is_err, read_text) = tool_result_texts(&events).pop().unwrap();
    assert!(!is_err, "agent(read) after re-enable failed: {read_text}");
    assert!(
        read_text.contains("analyze-workstation") && read_text.contains("completed"),
        "original leader must read surviving member after exposure replacement: {read_text}"
    );

    for action in [
        json!({ "action": "request", "agentId": remote_agent_id, "sessionId": member_sid, "prompt": "hijack" }),
        json!({ "action": "read", "agentId": remote_agent_id, "sessionId": member_sid }),
        json!({ "action": "message", "agentId": remote_agent_id, "sessionId": member_sid, "content": "hijack" }),
        json!({ "action": "cancel", "agentId": remote_agent_id, "sessionId": member_sid }),
        json!({ "action": "close", "agentId": remote_agent_id, "sessionId": member_sid }),
    ] {
        submit_agent_tool(&mut client_a, &leader2_id, action.clone()).await;
        let events = leader_events(&leader2).await;
        let (is_err, text) = tool_result_texts(&events).pop().unwrap();
        assert!(
            is_err && text.contains("team_member_not_found"),
            "different leader must be refused after exposure replacement for {action}, got err={is_err} text={text}"
        );
    }

    let wait_err = call_service::<MemberReply>(
        server_a.root(),
        "collaborationMember@workstation-b",
        "call",
        (MemberCall::Wait {
            leader_session_id: leader2_id.clone(),
            agent_id: bare_agent_id,
            session_id: member_sid.clone(),
            input_id: "fake-input".into(),
        },),
    )
    .await
    .expect_err("different leader Wait must be refused after exposure replacement");
    assert!(
        matches!(
            wait_err
                .data()
                .and_then(|value| serde_json::from_value::<MemberError>(value).ok()),
            Some(MemberError::MemberNotFound { .. })
        ),
        "expected MemberNotFound for foreign Wait, got {wait_err:?}"
    );

    drop(client_a);
    drop(client_b);
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[derive(Default)]
struct DelayedStartGate {
    delay_start: std::sync::atomic::AtomicBool,
    start_committed: tokio::sync::Notify,
    release_start_reply: tokio::sync::Notify,
    last_started: std::sync::Mutex<Option<(String, String)>>,
}

struct DelayedRemoteMemberPlugin {
    namespace: String,
    remote_service: String,
    gate: Arc<DelayedStartGate>,
}

impl DynPlugin for DelayedRemoteMemberPlugin {
    fn name(&self) -> &str {
        "DelayedRemoteMemberTest"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![Key::<CollaborationMembers>::of().erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let namespace = self.namespace.clone();
        let remote_service = self.remote_service.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            let members = ctx.require::<CollaborationMembers>()?;
            let root = ctx.root_ctx();
            let prefix = format!("{namespace}:");
            members
                .register(ctx, namespace, move |call| {
                    let root = root.clone();
                    let remote_service = remote_service.clone();
                    let prefix = prefix.clone();
                    let gate = gate.clone();
                    Box::pin(async move {
                        let is_start = matches!(call, MemberCall::Start { .. });
                        let strip = |id: String| -> Result<String, MemberError> {
                            id.strip_prefix(&prefix).map(str::to_owned).ok_or_else(|| {
                                MemberError::AgentNotFound {
                                    message: format!("unexpected agent {id}"),
                                }
                            })
                        };
                        let outgoing = match call {
                            MemberCall::Catalog { leader_session_id } => {
                                MemberCall::Catalog { leader_session_id }
                            }
                            MemberCall::Members { leader_session_id } => {
                                MemberCall::Members { leader_session_id }
                            }
                            MemberCall::Start {
                                leader_session_id,
                                request_id,
                                agent_id,
                                session_id,
                                cwd,
                                sender_agent_id,
                                sender_name,
                                prompt,
                            } => MemberCall::Start {
                                leader_session_id,
                                request_id,
                                agent_id: strip(agent_id)?,
                                session_id,
                                cwd,
                                sender_agent_id,
                                sender_name,
                                prompt,
                            },
                            MemberCall::Wait {
                                leader_session_id,
                                agent_id,
                                session_id,
                                input_id,
                            } => MemberCall::Wait {
                                leader_session_id,
                                agent_id: strip(agent_id)?,
                                session_id,
                                input_id,
                            },
                            MemberCall::Cancel {
                                leader_session_id,
                                agent_id,
                                session_id,
                                input_id,
                                reason,
                            } => MemberCall::Cancel {
                                leader_session_id,
                                agent_id: strip(agent_id)?,
                                session_id,
                                input_id,
                                reason,
                            },
                            MemberCall::Message {
                                leader_session_id,
                                sender_agent_id,
                                sender_name,
                                relation,
                                agent_id,
                                session_id,
                                content,
                                mode,
                            } => MemberCall::Message {
                                leader_session_id,
                                sender_agent_id,
                                sender_name,
                                relation,
                                agent_id: strip(agent_id)?,
                                session_id,
                                content,
                                mode,
                            },
                            MemberCall::Read {
                                leader_session_id,
                                agent_id,
                                session_id,
                                query,
                            } => MemberCall::Read {
                                leader_session_id,
                                agent_id: strip(agent_id)?,
                                session_id,
                                query,
                            },
                            MemberCall::Close {
                                leader_session_id,
                                agent_id,
                                session_id,
                            } => MemberCall::Close {
                                leader_session_id,
                                agent_id: strip(agent_id)?,
                                session_id,
                            },
                        };
                        let reply = call_service::<MemberReply>(
                            &root,
                            &remote_service,
                            "call",
                            (outgoing,),
                        )
                        .await
                        .map_err(|error| MemberError::Failed {
                            message: error.to_string(),
                        })?;
                        let rewritten = match reply {
                            MemberReply::Catalog { agents } => MemberReply::Catalog {
                                agents: agents
                                    .into_iter()
                                    .map(|mut entry| {
                                        entry.agent_id = format!("{prefix}{}", entry.agent_id);
                                        entry
                                    })
                                    .collect(),
                            },
                            MemberReply::Members { members } => MemberReply::Members {
                                members: members
                                    .into_iter()
                                    .map(|mut member| {
                                        member.agent_id = format!("{prefix}{}", member.agent_id);
                                        member
                                    })
                                    .collect(),
                            },
                            MemberReply::Started {
                                agent_id,
                                session_id,
                                input_id,
                            } => {
                                *gate.last_started.lock().unwrap() =
                                    Some((session_id.clone(), input_id.clone()));
                                MemberReply::Started {
                                    agent_id: format!("{prefix}{agent_id}"),
                                    session_id,
                                    input_id,
                                }
                            }
                            other => other,
                        };
                        if is_start && gate.delay_start.load(std::sync::atomic::Ordering::SeqCst) {
                            let release = gate.release_start_reply.notified();
                            tokio::pin!(release);
                            release.as_mut().enable();
                            gate.start_committed.notify_waiters();
                            release.await;
                        }
                        Ok(rewritten)
                    })
                })
                .map_err(|error| {
                    rutis::Error::from(rutis::host::ErrorKind::PluginFailed(Box::new(
                        std::io::Error::other(error.to_string()),
                    )))
                })?;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test]
async fn cross_app_server_members_late_start_reply_after_abort_cancels_new_and_reused_members() {
    let scratch = ScratchDir::new("remote-members-late-start");
    let a_base = scratch.path().join("app-a");
    let b_base = scratch.path().join("app-b");
    let a_work = a_base.join("workspace");
    let b_work = b_base.join("workspace");

    let peer_state = Arc::new(PeerScriptedState::default());
    let server_b = start_server_with_model(
        &b_base,
        &b_work,
        Arc::new(PeerScriptedModel::new(peer_state.clone())),
        |cfg| {
            cfg.peer_id = Some("app-b".into());
            cfg.expose_env = Some("peer-b".into());
        },
    )
    .await;
    let server_a = start_server_with_model(&a_base, &a_work, Arc::new(EchoModel), |cfg| {
        cfg.peer_id = Some("app-a".into());
    })
    .await;

    let (ch_a, ch_b) = memory::pair();
    let session_b_fiber = server_b.root().plugin(Session::new(ch_b));
    let session_a_fiber = server_a.root().plugin(Session::new(ch_a));
    wait_fiber_active(&session_b_fiber).await;
    wait_fiber_active(&session_a_fiber).await;

    let members_a = server_a.service::<CollaborationMembers>().unwrap();
    wait_member_namespace(&members_a, "external-agent:peer-b", true).await;

    let gate = Arc::new(DelayedStartGate::default());
    let delayed_fiber = server_a.root().plugin(DelayedRemoteMemberPlugin {
        namespace: "external-agent:delayed-peer".into(),
        remote_service: "collaborationMember@peer-b".into(),
        gate: gate.clone(),
    });
    wait_fiber_active(&delayed_fiber).await;
    wait_member_namespace(&members_a, "external-agent:delayed-peer", true).await;

    let mut client_a = Client::connect(&server_a).await;
    let create_leader = json!({
        "cwd": a_work.to_string_lossy(),
        "tools": ["agent"],
        "permissionPolicy": { "allowedTools": ["agent"] },
    });

    let leader_new_id =
        client_a.rpc("session.create", create_leader.clone()).await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
    let leader_new = server_a
        .agent()
        .unwrap()
        .get_session(&leader_new_id)
        .unwrap();

    submit_agent_tool(&mut client_a, &leader_new_id, json!({ "action": "list" })).await;
    let events = leader_events(&leader_new).await;
    let (_, list_text) = tool_result_texts(&events).pop().unwrap();
    let list_json: Value = serde_json::from_str(&list_text).unwrap();
    let delayed_agent_id = list_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|entry| {
            let id = entry["agentId"].as_str()?;
            id.starts_with("external-agent:delayed-peer:")
                .then(|| id.to_owned())
        })
        .unwrap();

    gate.delay_start
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let committed = gate.start_committed.notified();
    tokio::pin!(committed);
    committed.as_mut().enable();
    let turn_started = peer_state.block_started.notified();
    tokio::pin!(turn_started);
    turn_started.as_mut().enable();

    let submit = client_a
        .rpc(
            "session.submit",
            json!({
                "sessionId": leader_new_id,
                "branchId": "main",
                "text": format!(
                    "tool:agent {}",
                    json!({
                        "action": "request",
                        "agentId": delayed_agent_id,
                        "prompt": "block-on-peer-b",
                    })
                ),
                "mode": "queue",
            }),
        )
        .await;
    assert!(submit.get("error").is_none(), "{submit}");

    tokio::time::timeout(WAIT_TIMEOUT, committed)
        .await
        .expect("peer B committed new member Start before abort");
    tokio::time::timeout(WAIT_TIMEOUT, turn_started)
        .await
        .expect("peer B started new member blocking turn");

    let closed_new = tokio::time::timeout(
        Duration::from_secs(3),
        client_a.rpc("session.close", json!({ "sessionId": leader_new_id })),
    )
    .await
    .expect("session.close must not block on delayed Start reply");
    assert!(closed_new.get("error").is_none(), "{closed_new}");
    assert!(
        server_a
            .agent()
            .unwrap()
            .get_session(&leader_new_id)
            .is_none(),
        "aborted leader session must close cleanly with no request hold inserted"
    );

    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        !peer_state
            .block_cancelled
            .load(std::sync::atomic::Ordering::SeqCst),
        "peer B turn must still be running until late Started reply triggers cleanup"
    );
    let (new_remote_sid, _) = gate
        .last_started
        .lock()
        .unwrap()
        .clone()
        .expect("captured new remote session id");
    gate.release_start_reply.notify_waiters();

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !peer_state
        .block_cancelled
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "late Started reply for new member must cancel peer B turn"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let new_remote_session = server_b
        .agent()
        .unwrap()
        .get_session(&new_remote_sid)
        .expect("peer B new member session exists");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let b_events = leader_events(&new_remote_session).await;
        if b_events
            .iter()
            .any(|event| matches!(event.kind, EventKind::TurnEnd(_)))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "peer B new member turn must settle after late Started cancel"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    gate.delay_start
        .store(false, std::sync::atomic::Ordering::SeqCst);
    peer_state
        .block_cancelled
        .store(false, std::sync::atomic::Ordering::SeqCst);

    let leader_reuse_id =
        client_a.rpc("session.create", create_leader).await["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
    let leader_reuse = server_a
        .agent()
        .unwrap()
        .get_session(&leader_reuse_id)
        .unwrap();

    submit_agent_tool(
        &mut client_a,
        &leader_reuse_id,
        json!({
            "action": "request",
            "agentId": delayed_agent_id,
            "prompt": "analyze-workstation",
        }),
    )
    .await;
    let events = leader_events(&leader_reuse).await;
    let op_id = last_collaboration_request_op(&events);
    let (_, reused_sid, outcome, _) = wait_collaboration_result(&leader_reuse, &op_id).await;
    assert_eq!(outcome, CollaborationOutcome::Completed);

    gate.delay_start
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let committed = gate.start_committed.notified();
    tokio::pin!(committed);
    committed.as_mut().enable();
    let turn_started = peer_state.block_started.notified();
    tokio::pin!(turn_started);
    turn_started.as_mut().enable();

    let submit_reuse = client_a
        .rpc(
            "session.submit",
            json!({
                "sessionId": leader_reuse_id,
                "branchId": "main",
                "text": format!(
                    "tool:agent {}",
                    json!({
                        "action": "request",
                        "agentId": delayed_agent_id,
                        "sessionId": reused_sid,
                        "prompt": "block-on-peer-b",
                    })
                ),
                "mode": "queue",
            }),
        )
        .await;
    assert!(submit_reuse.get("error").is_none(), "{submit_reuse}");

    tokio::time::timeout(WAIT_TIMEOUT, committed)
        .await
        .expect("peer B committed reused member Start before abort");
    tokio::time::timeout(WAIT_TIMEOUT, turn_started)
        .await
        .expect("peer B started reused member blocking turn");

    let closed_reuse = tokio::time::timeout(
        Duration::from_secs(3),
        client_a.rpc("session.close", json!({ "sessionId": leader_reuse_id })),
    )
    .await
    .expect("session.close must not block on delayed reused Start reply");
    assert!(closed_reuse.get("error").is_none(), "{closed_reuse}");
    assert!(
        server_a
            .agent()
            .unwrap()
            .get_session(&leader_reuse_id)
            .is_none(),
        "aborted reuse leader session must close cleanly with no request hold inserted"
    );

    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        !peer_state
            .block_cancelled
            .load(std::sync::atomic::Ordering::SeqCst),
        "peer B reused turn must still be running until late Started reply triggers cleanup"
    );
    gate.release_start_reply.notify_waiters();

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while !peer_state
        .block_cancelled
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "late Started reply for reused member must cancel peer B turn"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reused_remote_session = server_b
        .agent()
        .unwrap()
        .get_session(&reused_sid)
        .expect("peer B reused member session exists");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let b_events = leader_events(&reused_remote_session).await;
        let turn_ends = b_events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::TurnEnd(_)))
            .count();
        if turn_ends >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "peer B reused member second turn must settle after late Started cancel"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let leader_drop_id = client_a
        .rpc(
            "session.create",
            json!({
                "cwd": a_work.to_string_lossy(),
                "tools": ["agent"],
                "permissionPolicy": { "allowedTools": ["agent"] },
            }),
        )
        .await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader_drop = server_a
        .agent()
        .unwrap()
        .get_session(&leader_drop_id)
        .unwrap();

    gate.delay_start
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let committed = gate.start_committed.notified();
    tokio::pin!(committed);
    committed.as_mut().enable();
    let submit_drop = client_a
        .rpc(
            "session.submit",
            json!({
                "sessionId": leader_drop_id,
                "branchId": "main",
                "text": format!(
                    "tool:agent {}",
                    json!({
                        "action": "request",
                        "agentId": delayed_agent_id,
                        "prompt": "analyze-workstation",
                    })
                ),
                "mode": "queue",
            }),
        )
        .await;
    assert!(submit_drop.get("error").is_none(), "{submit_drop}");
    tokio::time::timeout(WAIT_TIMEOUT, committed)
        .await
        .expect("peer B committed Start before transport drop");

    let _ = delayed_fiber.dispose().await;
    wait_member_namespace(&members_a, "external-agent:delayed-peer", false).await;

    let idle_drop = client_a
        .rpc(
            "session.idle",
            json!({ "sessionId": leader_drop_id, "branchId": "main" }),
        )
        .await;
    assert!(idle_drop.get("error").is_none(), "{idle_drop}");
    let drop_events = leader_events(&leader_drop).await;
    let (is_err, drop_text) = tool_result_texts(&drop_events).pop().unwrap();
    assert!(
        is_err && drop_text.contains("unconfirmed") && drop_text.contains("agent(list)"),
        "transport loss during Start must report unconfirmed remote outcome, got err={is_err} text={drop_text}"
    );

    let _ = session_a_fiber.dispose().await;
    let _ = session_b_fiber.dispose().await;
    drop(client_a);
    server_a.shutdown();
    server_b.shutdown();
    server_a.join().await.unwrap();
    server_b.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn exposure_peers_lists_and_revokes_paired_computers() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().unwrap();
    let base = scratch.path().join("host");
    let work = base.join("workspace");
    std::fs::create_dir_all(&work).unwrap();

    let helper_path = scratch.path().join("fake-dim-sharing-peers.sh");
    let state_file = scratch.path().join("revoked-id");
    let initial_peers = json!([
        {
            "id": "peer-lan-1",
            "name": "MacBook Pro",
            "transport": "lan",
            "pairedAt": "2026-12-29T01:00:00Z",
            "lastConnectedAt": "2026-12-29T05:30:00Z",
            "connected": true,
            "activeConnections": 1
        },
        {
            "id": "legacy",
            "name": "Pre-upgrade pairings (shared credential)",
            "transport": "legacy",
            "legacy": true,
            "lastConnectedAt": "2026-12-28T20:00:00Z",
            "connected": false,
            "activeConnections": 0
        }
    ]);
    let after_revoke_peers = json!([
        {
            "id": "legacy",
            "name": "Pre-upgrade pairings (shared credential)",
            "transport": "legacy",
            "legacy": true,
            "lastConnectedAt": "2026-12-28T20:00:00Z",
            "connected": false,
            "activeConnections": 0
        }
    ]);
    let revoke_reply = json!({
        "revoked": true,
        "id": "peer-lan-1",
        "name": "MacBook Pro",
        "peers": after_revoke_peers
    });
    let helper_script = format!(
        "#!/bin/sh\nif [ \"$3\" = \"peers\" ]; then\n  if [ -f '{}' ]; then\n    printf '%s\\n' '{}'\n  else\n    printf '%s\\n' '{}'\n  fi\n  exit 0\nfi\nif [ \"$3\" = \"revoke\" ]; then\n  if [ \"$4\" = \"peer-lan-1\" ]; then\n    printf '%s' \"$4\" > '{}'\n    printf '%s\\n' '{}'\n    exit 0\n  fi\n  if [ \"$4\" = \"peer-stuck\" ]; then\n    echo 'credential revoked for Stuck (peer-stuck), but 1 active connection(s) did not finish disconnecting: context deadline exceeded' >&2\n    exit 1\n  fi\n  echo 'paired computer not found' >&2\n  exit 1\nfi\nexit 1\n",
        state_file.display(),
        after_revoke_peers,
        initial_peers,
        state_file.display(),
        revoke_reply
    );
    std::fs::write(&helper_path, helper_script).unwrap();
    std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let server = start_server(&base, &work, |cfg| {
        cfg.sharing_helper = Some(helper_path.clone());
    })
    .await;
    let mut client = Client::connect(&server).await;

    let listed = client.rpc("environments.exposure.peers", json!({})).await;
    assert!(listed.get("error").is_none(), "{listed}");
    assert_eq!(listed["result"]["available"], true);
    assert_eq!(listed["result"]["peers"].as_array().unwrap().len(), 2);
    assert_eq!(listed["result"]["peers"][0]["id"], "peer-lan-1");
    assert_eq!(listed["result"]["peers"][0]["name"], "MacBook Pro");
    assert_eq!(listed["result"]["peers"][0]["transport"], "lan");
    assert_eq!(listed["result"]["peers"][0]["connected"], true);
    assert_eq!(listed["result"]["peers"][1]["id"], "legacy");
    assert_eq!(listed["result"]["peers"][1]["legacy"], true);

    let invalid = client
        .rpc("environments.exposure.revoke", json!({ "id": "  " }))
        .await;
    assert!(invalid.get("error").is_some(), "{invalid}");

    let missing = client
        .rpc(
            "environments.exposure.revoke",
            json!({ "id": "unknown-id" }),
        )
        .await;
    assert_eq!(
        missing["error"]["data"]["appError"],
        "exposure_peer_not_found"
    );

    let incomplete = client
        .rpc(
            "environments.exposure.revoke",
            json!({ "id": "peer-stuck" }),
        )
        .await;
    assert_eq!(
        incomplete["error"]["data"]["appError"],
        "exposure_revoke_disconnect_incomplete"
    );

    let revoked = client
        .rpc(
            "environments.exposure.revoke",
            json!({ "id": "peer-lan-1" }),
        )
        .await;
    assert!(revoked.get("error").is_none(), "{revoked}");
    assert_eq!(revoked["result"]["revoked"], true);
    assert_eq!(revoked["result"]["id"], "peer-lan-1");
    assert_eq!(revoked["result"]["peers"].as_array().unwrap().len(), 1);
    assert_eq!(revoked["result"]["peers"][0]["id"], "legacy");

    let listed_after = client.rpc("environments.exposure.peers", json!({})).await;
    assert!(listed_after.get("error").is_none(), "{listed_after}");
    assert_eq!(listed_after["result"]["peers"].as_array().unwrap().len(), 1);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
