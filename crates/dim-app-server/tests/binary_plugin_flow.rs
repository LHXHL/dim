use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dim_agent_capabilities::agent_loop::external_agent::{
    AvailabilityState, CommitBatchReply, CommitBatchRequest, ConfigListReply, ConfigListRequest,
    ConfigPatchReply, ConfigPatchRequest, DescribeReply, DescribeRequest, EmitProgressReply,
    EmitProgressRequest, ExternalAgentError, ExternalModelEntry, ExternalStepFact,
    FEATURE_AGENT_DRIVERS_V1, PROTOCOL_VERSION, ProbeReply, ProbeRequest, ProgressKind,
    SERVICE_EXTERNAL_TURN_SINK, SessionCloseReply, SessionCloseRequest, TurnOutcome, TurnRunReply,
    TurnRunRequest,
};
use dim_agent_capabilities::defaults;
use dim_agent_capabilities::defaults::adapters::MockTools;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::{ContentBlock, ROOT_BRANCH_ID};
use dim_app_server::plugin_manager::session_typescript::{RuntimeState, RuntimeStatus};
use dim_app_server::{RunningServer, ServerConfig, serve};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, PluginFactory, TypeKey};
use rutis_bridge::session::{
    HostDispatch, Reply as BridgeReply, Value as BridgeValue, call_service, host_key,
};
use rutis_bridge::{
    Installed, LocalId, PeerId, PluginCatalog, Session, StaticCatalog, catalog_key,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(unix)]
type LocalStream = tokio::net::UnixStream;
#[cfg(windows)]
type LocalStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixtureConfig {
    #[serde(default = "default_driver_id")]
    driver_id: String,
    #[serde(default = "default_display_name")]
    display_name: String,
    #[serde(default = "default_greeting")]
    greeting: String,
    #[serde(default)]
    crash_immediately: bool,
}

fn default_driver_id() -> String {
    "binary-test".into()
}

fn default_display_name() -> String {
    "Binary Fixture Agent".into()
}

fn default_greeting() -> String {
    "hello-from-binary".into()
}

fn bridge_err(error: ExternalAgentError) -> rutis_bridge::session::Error {
    let data = serde_json::to_value(&error).ok();
    rutis_bridge::exports::failure("ExternalAgentError", error.code(), error.to_string(), data)
}

fn decode_single_arg<T: serde::de::DeserializeOwned>(
    args: BridgeValue,
) -> Result<T, rutis_bridge::session::Error> {
    let items = args.list()?;
    if items.len() != 1 {
        return Err(bridge_err(ExternalAgentError::InvalidInput {
            message: format!("expected 1 argument, got {}", items.len()),
        }));
    }
    let json = items.into_iter().next().unwrap().json()?;
    serde_json::from_value(json).map_err(|error| {
        bridge_err(ExternalAgentError::InvalidInput {
            message: error.to_string(),
        })
    })
}

fn decode_turn_run(args: BridgeValue) -> Result<TurnRunRequest, rutis_bridge::session::Error> {
    let mut items = args.list()?;
    if items.is_empty() || items.len() > 2 {
        return Err(bridge_err(ExternalAgentError::InvalidInput {
            message: format!("expected 1 or 2 arguments, got {}", items.len()),
        }));
    }
    let json = items.remove(0).json()?;
    serde_json::from_value(json).map_err(|error| {
        bridge_err(ExternalAgentError::InvalidInput {
            message: error.to_string(),
        })
    })
}

struct FixtureDriverService {
    ctx: Ctx,
    anchor: String,
    config: FixtureConfig,
}

impl HostDispatch for FixtureDriverService {
    fn methods(&self) -> Option<Value> {
        Some(json!({
            "describe": "async",
            "probe": "async",
            "turnRun": "async",
            "sessionClose": "async",
            "configList": "async",
            "configPatch": "async",
        }))
    }

    fn invoke(&self, method: &str, args: BridgeValue) -> BridgeReply {
        match method {
            "describe" => {
                let _: DescribeRequest = decode_single_arg(args)?;
                let reply = DescribeReply {
                    driver_id: self.config.driver_id.clone(),
                    display_name: self.config.display_name.clone(),
                    description: "Standalone Rust binary fixture driver".into(),
                    protocol_version: PROTOCOL_VERSION,
                    config_domains: vec!["mcp".into()],
                    multi_root_cwd: false,
                    subagents: false,
                    prior_history: false,
                };
                let value = serde_json::to_value(reply).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "probe" => {
                let _: ProbeRequest = decode_single_arg(args)?;
                let reply = ProbeReply {
                    availability: AvailabilityState::Ready,
                    cli_version: Some(format!("pid:{}", std::process::id())),
                    detail: Some(self.anchor.clone()),
                    models: vec![ExternalModelEntry {
                        model_id: "binary-v1".into(),
                        display_name: "Binary V1".into(),
                        reasoning_efforts: vec!["low".into(), "high".into()],
                        context_window: Some(64_000),
                    }],
                    default_model_id: Some("binary-v1".into()),
                };
                let value = serde_json::to_value(reply).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "configList" => {
                let _: ConfigListRequest = decode_single_arg(args)?;
                let value = serde_json::to_value(ConfigListReply {
                    revision: "rev-1".into(),
                    entries: Vec::new(),
                })
                .unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "configPatch" => {
                let req: ConfigPatchRequest = decode_single_arg(args)?;
                if req.entry_id == "crash" {
                    tokio::spawn(async {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        std::process::exit(99);
                    });
                }
                let value = serde_json::to_value(ConfigPatchReply {
                    revision: "rev-2".into(),
                })
                .unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "sessionClose" => {
                let _: SessionCloseRequest = decode_single_arg(args)?;
                let value = serde_json::to_value(SessionCloseReply {}).unwrap();
                Ok(BridgeValue::future(async move { Ok(value.into()) }))
            }
            "turnRun" => {
                let req = decode_turn_run(args)?;
                let ctx = self.ctx.clone();
                let greeting = self.config.greeting.clone();
                let prompt = req
                    .input
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(BridgeValue::future(async move {
                    let reply_text = format!("{greeting}: {prompt}");
                    let _: EmitProgressReply = call_service(
                        &ctx,
                        SERVICE_EXTERNAL_TURN_SINK,
                        "emitProgress",
                        (EmitProgressRequest {
                            turn_id: req.turn_id.clone(),
                            kind: ProgressKind::Text,
                            part_id: "text-1".into(),
                            call_id: None,
                            delta: reply_text.clone(),
                        },),
                    )
                    .await?;
                    let _: CommitBatchReply = call_service(
                        &ctx,
                        SERVICE_EXTERNAL_TURN_SINK,
                        "commitBatch",
                        (CommitBatchRequest {
                            turn_id: req.turn_id.clone(),
                            events: vec![ExternalStepFact::Text { delta: reply_text }],
                        },),
                    )
                    .await?;
                    let value = serde_json::to_value(TurnRunReply {
                        outcome: TurnOutcome::Completed,
                        resume_token: Some("binary-tok-1".into()),
                    })
                    .unwrap();
                    Ok(value.into())
                }))
            }
            other => Err(bridge_err(ExternalAgentError::Unsupported {
                message: format!("unknown method {other}"),
            })),
        }
    }
}

struct FixturePlugin {
    name: String,
    anchor: String,
    config: FixtureConfig,
}

impl DynPlugin for FixturePlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![host_key(SERVICE_EXTERNAL_TURN_SINK).erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            if self.config.crash_immediately {
                std::process::exit(42);
            }
            let service_name = format!("externalAgent@{}", self.config.driver_id);
            let service: Arc<dyn HostDispatch> = Arc::new(FixtureDriverService {
                ctx: ctx.clone(),
                anchor: self.anchor.clone(),
                config: self.config.clone(),
            });
            ctx.provide_at(host_key(&service_name), service)?;
            Ok(Effect::Done)
        })
    }
}

struct FixturePluginFactory {
    name: &'static str,
    anchor: String,
}

impl PluginFactory<Value> for FixturePluginFactory {
    fn name(&self) -> &str {
        self.name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![host_key(SERVICE_EXTERNAL_TURN_SINK).erase()]
    }

    fn validate_config(&self, config: &Value) -> rutis::Result<()> {
        let _: FixtureConfig = serde_json::from_value(config.clone())
            .map_err(|error| rutis::Error::msg(error.to_string()))?;
        Ok(())
    }

    fn build(&self, config: &Value) -> rutis::Result<Box<dyn DynPlugin>> {
        let config: FixtureConfig = serde_json::from_value(config.clone())
            .map_err(|error| rutis::Error::msg(error.to_string()))?;
        Ok(Box::new(FixturePlugin {
            name: self.name.to_owned(),
            anchor: self.anchor.clone(),
            config,
        }))
    }
}

fn run_fixture_child(args: Vec<String>) -> std::process::ExitCode {
    let channel_arg = args[1].clone();
    let mut id = None;
    let mut anchor = String::new();
    let mut index = 2;
    while index < args.len() {
        if args[index] == "--id" && index + 1 < args.len() {
            id = Some(args[index + 1].clone());
            index += 2;
        } else {
            anchor = args[index].clone();
            index += 1;
        }
    }
    let Some(id) = id else {
        eprintln!("missing --id argument");
        return std::process::ExitCode::from(2);
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fixture tokio runtime");
    let result: Result<(), String> = runtime.block_on(async move {
        let channel = rutis_bridge::pipe::given(&channel_arg)
            .await
            .map_err(|error| error.to_string())?;
        let root = Ctx::root().map_err(|error| error.to_string())?;
        let peer = PeerId::new(id).map_err(|error| error.to_string())?;
        root.provide(LocalId(peer))
            .map_err(|error| error.to_string())?;
        let catalog: Arc<dyn PluginCatalog> = Arc::new(
            StaticCatalog::new()
                .with(
                    "binary-driver",
                    Installed::new(FixturePluginFactory {
                        name: "binary-driver",
                        anchor: anchor.clone(),
                    }),
                )
                .with(
                    "alt-binary-driver",
                    Installed::new(FixturePluginFactory {
                        name: "alt-binary-driver",
                        anchor: anchor.clone(),
                    }),
                )
                .with(
                    "crash-driver",
                    Installed::new(FixturePluginFactory {
                        name: "crash-driver",
                        anchor,
                    }),
                ),
        );
        root.provide_at(catalog_key(), catalog)
            .map_err(|error| error.to_string())?;
        let session = root.plugin(Session::new(channel));
        let mut states = session.watch();
        loop {
            let state = states.borrow_and_update().state;
            if matches!(state, FiberState::Failed | FiberState::Disposed) {
                break;
            }
            if states.changed().await.is_err() {
                break;
            }
        }
        let _ = root.shutdown().await;
        Ok(())
    });
    if let Err(error) = result {
        eprintln!("binary plugin fixture error: {error}");
        return std::process::ExitCode::from(1);
    }
    std::process::ExitCode::SUCCESS
}

struct RpcClient {
    stream: BufReader<LocalStream>,
    next_id: u64,
}

impl RpcClient {
    async fn connect(server: &RunningServer) -> Self {
        #[cfg(unix)]
        let stream = {
            let path = server.unix_path.as_ref().expect("unix socket path");
            tokio::net::UnixStream::connect(path)
                .await
                .expect("unix socket connect")
        };
        #[cfg(windows)]
        let stream = {
            let pipe = server.pipe_name.as_deref().expect("named pipe name");
            tokio::net::windows::named_pipe::ClientOptions::new()
                .open(pipe)
                .expect("named pipe connect")
        };
        let mut client = Self {
            stream: BufReader::new(stream),
            next_id: 0,
        };
        let hello = client
            .rpc(
                "hello",
                json!({
                    "protocolVersion": 4,
                    "clientKind": "cli",
                    "clientName": "binary-plugin-flow",
                    "features": [FEATURE_AGENT_DRIVERS_V1],
                }),
            )
            .await;
        assert!(hello.get("result").is_some(), "hello failed: {hello}");
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.stream
            .get_mut()
            .write_all(line.as_bytes())
            .await
            .expect("write rpc");
        self.stream.get_mut().flush().await.expect("flush rpc");
        loop {
            let message = self.read_message().await;
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    async fn read_message(&mut self) -> Value {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(20), self.stream.read_line(&mut line))
            .await
            .expect("rpc read timeout")
            .expect("rpc read");
        assert!(read > 0, "rpc connection closed unexpectedly");
        serde_json::from_str(&line).expect("valid jsonrpc frame")
    }
}

fn temp_home(label: &str) -> PathBuf {
    #[cfg(unix)]
    let base = PathBuf::from("/tmp");
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    let dir = base.join(format!(
        "dm-bin-{label}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir.canonicalize().unwrap()
}

fn binary_filename(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

fn install_fixture_binary(plugin_dir: &Path, relative_stem: &str) -> String {
    let rel = format!("bin/{}", binary_filename(relative_stem));
    let dest = plugin_dir.join(&rel);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    let exe = std::env::current_exe().expect("current test executable");
    if std::fs::hard_link(&exe, &dest).is_err() {
        std::fs::copy(&exe, &dest).expect("copy fixture executable");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    rel
}

fn write_binary_plugin_dir(
    dir: &Path,
    manifest_name: &str,
    driver_id: &str,
    display_name: &str,
    greeting: &str,
    crash_immediately: bool,
    binary_stem: &str,
) {
    std::fs::create_dir_all(dir).unwrap();
    let entry = install_fixture_binary(dir, binary_stem);
    let manifest = json!({
        "name": manifest_name,
        "version": "0.1.0",
        "code": {
            "runtime": "binary",
            "entry": entry,
            "inject": [SERVICE_EXTERNAL_TURN_SINK],
            "provides": {
                format!("externalAgent@{driver_id}"): {
                    "describe": "async",
                    "probe": "async",
                    "turnRun": "async",
                    "sessionClose": "async",
                    "configList": "async",
                    "configPatch": "async",
                }
            },
            "config": {
                "driverId": driver_id,
                "displayName": display_name,
                "greeting": greeting,
                "crashImmediately": crash_immediately,
            }
        }
    });
    std::fs::write(dir.join("dim-plugin.json"), manifest.to_string()).unwrap();
}

async fn start_server(home: &Path, defaults_json: Value) -> RunningServer {
    let defaults = home.join("defaults.json");
    std::fs::write(&defaults, defaults_json.to_string()).unwrap();
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    let mut config = ServerConfig {
        file_roots: vec![workspace],
        product_home: Some(home.to_owned()),
        target_home: Some(home.join("rust")),
        plugin_defaults: Some(defaults),
        session_typescript: None,
        websocket_address: None,
        ..Default::default()
    };
    #[cfg(unix)]
    {
        config.unix_path = Some(home.join("server.sock"));
    }
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(
            r"\\.\pipe\dim-bin-plugin-{}",
            uuid::Uuid::new_v4().simple()
        ));
    }
    serve(builder, config).await.expect("start dim-app-server")
}

async fn wait_plugin_status(client: &mut RpcClient, name: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let list = client.rpc("plugin.list", json!({})).await;
        if let Some(item) = list["result"]
            .as_array()
            .and_then(|items| items.iter().find(|entry| entry["name"] == name))
            && item["status"] == expected
        {
            return item.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for plugin {name} to reach {expected}: {list}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_agent_present(client: &mut RpcClient, agent_id: &str, present: bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let list = client.rpc("agent.list", json!({})).await;
        let found = list["result"]
            .as_array()
            .and_then(|agents| agents.iter().find(|agent| agent["agentId"] == agent_id))
            .cloned();
        match (present, found) {
            (true, Some(agent)) => return agent,
            (false, None) => return list,
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for agent {agent_id} present={present}: {list}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn app_error(reply: &Value) -> &str {
    reply["error"]["data"]["appError"]
        .as_str()
        .unwrap_or_default()
}

async fn test_binary_plugin_end_to_end_without_node_or_python() {
    let home = temp_home("e2e");
    let server = start_server(
        &home,
        json!({"plugins": {}, "locked": ["PluginManager", "Rpc", "Transport"]}),
    )
    .await;
    let mut client = RpcClient::connect(&server).await;

    let plugin_src = home.join("src/binary-driver");
    write_binary_plugin_dir(
        &plugin_src,
        "binary-driver",
        "binary-test",
        "Binary Fixture Agent",
        "hello-from-rust-binary",
        false,
        "driver-v1",
    );

    let installed = client
        .rpc("plugin.install", json!({"source": {"path": plugin_src}}))
        .await;
    assert!(
        installed.get("result").is_some(),
        "install failed: {installed}"
    );

    let status = wait_plugin_status(&mut client, "binary-driver", "running").await;
    assert!(
        status["provides"]
            .as_array()
            .is_some_and(|services| services.iter().any(|s| s == "externalAgent@binary-test")),
        "expected externalAgent@binary-test in provides: {status}"
    );

    let agent = wait_agent_present(&mut client, "external:binary-test", true).await;
    assert_eq!(agent["name"], "Binary Fixture Agent");
    assert_eq!(agent["driver"]["displayName"], "Binary Fixture Agent");

    let probed = client
        .rpc(
            "agent.driver.probe",
            json!({"agentId": "external:binary-test"}),
        )
        .await;
    assert_eq!(probed["result"]["availability"], "ready", "{probed}");
    let pid1 = probed["result"]["cliVersion"]
        .as_str()
        .expect("cliVersion with pid")
        .to_owned();
    assert!(pid1.starts_with("pid:"), "{pid1}");
    assert_ne!(
        pid1,
        format!("pid:{}", std::process::id()),
        "binary plugin must run in a separate OS process"
    );

    let created = client
        .rpc(
            "session.create",
            json!({
                "agentId": "external:binary-test",
                "cwd": home.join("workspace"),
            }),
        )
        .await;
    assert!(
        created.get("result").is_some(),
        "session.create failed: {created}"
    );
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_owned();
    let attached = client
        .rpc("session.attach", json!({"sessionId": session_id}))
        .await;
    assert!(
        attached.get("result").is_some(),
        "session.attach failed: {attached}"
    );

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": ROOT_BRANCH_ID,
                "text": "ping from host",
            }),
        )
        .await;
    assert!(
        submitted.get("result").is_some(),
        "submit failed: {submitted}"
    );

    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session_id, "branchId": ROOT_BRANCH_ID}),
        )
        .await;
    assert!(idle.get("result").is_some(), "session.idle failed: {idle}");

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": session_id, "branchId": ROOT_BRANCH_ID}),
        )
        .await;
    let events = history["result"]["events"]
        .as_array()
        .expect("history events");
    assert!(
        events.iter().any(|event| {
            event["type"] == "step"
                && event["name"] == "text"
                && event["data"]["delta"].as_str().is_some_and(|delta| {
                    delta.contains("hello-from-rust-binary:") && delta.contains("ping from host")
                })
        }),
        "expected assistant text committed through externalTurnSink: {history}"
    );

    let reloaded = client
        .rpc("plugin.reload", json!({"name": "binary-driver"}))
        .await;
    assert!(
        reloaded.get("result").is_some(),
        "reload failed: {reloaded}"
    );
    wait_plugin_status(&mut client, "binary-driver", "running").await;
    wait_agent_present(&mut client, "external:binary-test", true).await;
    let probed2 = client
        .rpc(
            "agent.driver.probe",
            json!({"agentId": "external:binary-test"}),
        )
        .await;
    let pid2 = probed2["result"]["cliVersion"]
        .as_str()
        .expect("reloaded pid")
        .to_owned();
    assert_ne!(pid2, pid1, "plugin.reload must restart the binary process");

    write_binary_plugin_dir(
        &plugin_src,
        "binary-driver",
        "binary-test",
        "Binary Fixture Agent",
        "updated-entry",
        false,
        "driver-v2",
    );
    let reloaded2 = client
        .rpc("plugin.reload", json!({"name": "binary-driver"}))
        .await;
    assert!(
        reloaded2.get("result").is_some(),
        "reload after entry path update failed: {reloaded2}"
    );
    wait_plugin_status(&mut client, "binary-driver", "running").await;
    wait_agent_present(&mut client, "external:binary-test", true).await;
    let probed3 = client
        .rpc(
            "agent.driver.probe",
            json!({"agentId": "external:binary-test"}),
        )
        .await;
    let pid3 = probed3["result"]["cliVersion"]
        .as_str()
        .expect("updated entry pid")
        .to_owned();
    assert_ne!(
        pid3, pid2,
        "changing code.entry and reloading must reconcile and restart with the new binary"
    );

    let disabled = client
        .rpc("plugin.disable", json!({"name": "binary-driver"}))
        .await;
    assert!(
        disabled.get("result").is_some(),
        "disable failed: {disabled}"
    );
    wait_plugin_status(&mut client, "binary-driver", "off").await;
    wait_agent_present(&mut client, "external:binary-test", false).await;

    let removed = client
        .rpc("plugin.remove", json!({"id": "binary-driver"}))
        .await;
    assert!(removed.get("result").is_some(), "remove failed: {removed}");

    drop(client);
    server.shutdown();
    server.join().await.expect("shutdown server");
    let _ = std::fs::remove_dir_all(&home);
}

async fn test_binary_plugin_slot_replacement_uses_manifest_name() {
    let home = temp_home("slot-replace");
    let shipped_slot = home.join("shipped/codex");
    std::fs::create_dir_all(shipped_slot.join("skills")).unwrap();
    std::fs::write(
        shipped_slot.join("dim-plugin.json"),
        json!({"name": "codex", "skills": "skills"}).to_string(),
    )
    .unwrap();

    let server = start_server(
        &home,
        json!({
            "plugins": {"codex": shipped_slot},
            "locked": ["PluginManager", "Rpc", "Transport"],
        }),
    )
    .await;
    let mut client = RpcClient::connect(&server).await;

    let alt_src = home.join("src/alt-binary-driver");
    write_binary_plugin_dir(
        &alt_src,
        "alt-binary-driver",
        "alt-codex",
        "Alt Binary Codex",
        "from-alt-slot",
        false,
        "alt-driver",
    );

    let installed = client
        .rpc(
            "plugin.install",
            json!({"source": {"path": alt_src}, "replace": "codex"}),
        )
        .await;
    assert!(
        installed.get("result").is_some(),
        "slot replace install failed: {installed}"
    );
    assert_eq!(installed["result"]["name"], "codex");

    wait_plugin_status(&mut client, "codex", "running").await;
    let agent = wait_agent_present(&mut client, "external:alt-codex", true).await;
    assert_eq!(agent["name"], "Alt Binary Codex");
    assert_eq!(agent["driver"]["displayName"], "Alt Binary Codex");

    drop(client);
    server.shutdown();
    server.join().await.expect("shutdown server");
    let _ = std::fs::remove_dir_all(&home);
}

async fn test_binary_plugin_crash_recovery_and_circuit_breaker() {
    let home = temp_home("crash");
    let server = start_server(
        &home,
        json!({"plugins": {}, "locked": ["PluginManager", "Rpc", "Transport"]}),
    )
    .await;
    let mut client = RpcClient::connect(&server).await;

    let recoverable_src = home.join("src/binary-driver");
    write_binary_plugin_dir(
        &recoverable_src,
        "binary-driver",
        "crash-recover",
        "Recoverable Binary Agent",
        "recovered",
        false,
        "recover-driver",
    );
    let installed = client
        .rpc(
            "plugin.install",
            json!({"source": {"path": recoverable_src}}),
        )
        .await;
    assert!(installed.get("result").is_some(), "{installed}");
    wait_plugin_status(&mut client, "binary-driver", "running").await;
    wait_agent_present(&mut client, "external:crash-recover", true).await;

    let pid1 = client
        .rpc(
            "agent.driver.probe",
            json!({"agentId": "external:crash-recover"}),
        )
        .await["result"]["cliVersion"]
        .as_str()
        .expect("initial pid")
        .to_owned();

    let patched = client
        .rpc(
            "agent.driver.config.patch",
            json!({
                "agentId": "external:crash-recover",
                "domain": "mcp",
                "scope": "user",
                "entryId": "crash",
                "patch": {},
            }),
        )
        .await;
    assert!(patched.get("result").is_some(), "{patched}");

    let deadline = Instant::now() + Duration::from_secs(20);
    let pid2 = loop {
        let probed = client
            .rpc(
                "agent.driver.probe",
                json!({"agentId": "external:crash-recover"}),
            )
            .await;
        if let Some(version) = probed["result"]["cliVersion"].as_str()
            && version != pid1
        {
            break version.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for crashed binary plugin to recover with a new PID"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_ne!(pid2, pid1);

    let broken_src = home.join("src/crash-driver");
    write_binary_plugin_dir(
        &broken_src,
        "crash-driver",
        "always-crash",
        "Always Crash Agent",
        "never",
        true,
        "crash-driver",
    );
    let broken = client
        .rpc("plugin.install", json!({"source": {"path": broken_src}}))
        .await;
    assert!(broken.get("result").is_some(), "{broken}");

    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Some(status) = server
            .root()
            .get_at(&RuntimeStatus::key("bin-crash-driver"))
            && matches!(status.state(), RuntimeState::Down(ref why) if why.contains("circuit breaker open"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for circuit breaker to open: {:?}",
            server
                .root()
                .get_at(&RuntimeStatus::key("bin-crash-driver"))
                .map(|s| s.state())
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    wait_plugin_status(&mut client, "crash-driver", "failed").await;

    drop(client);
    server.shutdown();
    server.join().await.expect("shutdown server");
    let _ = std::fs::remove_dir_all(&home);
}

async fn test_binary_plugin_manifest_validation_rejects_invalid_configs() {
    let home = temp_home("validation");
    let server = start_server(
        &home,
        json!({"plugins": {}, "locked": ["PluginManager", "Rpc", "Transport"]}),
    )
    .await;
    let mut client = RpcClient::connect(&server).await;

    let bad_runtime = home.join("src/bad-runtime");
    std::fs::create_dir_all(&bad_runtime).unwrap();
    std::fs::write(bad_runtime.join("main.js"), "").unwrap();
    std::fs::write(
        bad_runtime.join("dim-plugin.json"),
        json!({"name": "bad-runtime", "code": {"runtime": "ruby", "entry": "main.js"}}).to_string(),
    )
    .unwrap();
    let reply = client
        .rpc("plugin.install", json!({"source": {"path": bad_runtime}}))
        .await;
    assert_eq!(app_error(&reply), "invalid_manifest", "{reply}");

    let binary_not_isolated = home.join("src/binary-not-isolated");
    std::fs::create_dir_all(&binary_not_isolated).unwrap();
    let bin_entry = install_fixture_binary(&binary_not_isolated, "driver");
    std::fs::write(
        binary_not_isolated.join("dim-plugin.json"),
        json!({
            "name": "binary-not-isolated",
            "code": {"runtime": "binary", "entry": bin_entry, "isolated": false}
        })
        .to_string(),
    )
    .unwrap();
    let reply = client
        .rpc(
            "plugin.install",
            json!({"source": {"path": binary_not_isolated}}),
        )
        .await;
    assert_eq!(app_error(&reply), "invalid_manifest", "{reply}");

    let node_py = home.join("src/node-py");
    std::fs::create_dir_all(&node_py).unwrap();
    std::fs::write(node_py.join("main.py"), "").unwrap();
    std::fs::write(
        node_py.join("dim-plugin.json"),
        json!({"name": "node-py", "code": {"runtime": "node", "entry": "main.py"}}).to_string(),
    )
    .unwrap();
    let reply = client
        .rpc("plugin.install", json!({"source": {"path": node_py}}))
        .await;
    assert_eq!(app_error(&reply), "invalid_manifest", "{reply}");

    let python_js = home.join("src/python-js");
    std::fs::create_dir_all(&python_js).unwrap();
    std::fs::write(python_js.join("main.js"), "").unwrap();
    std::fs::write(
        python_js.join("dim-plugin.json"),
        json!({"name": "python-js", "code": {"runtime": "python", "entry": "main.js"}}).to_string(),
    )
    .unwrap();
    let reply = client
        .rpc("plugin.install", json!({"source": {"path": python_js}}))
        .await;
    assert_eq!(app_error(&reply), "invalid_manifest", "{reply}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let non_exec = home.join("src/non-exec");
        std::fs::create_dir_all(&non_exec).unwrap();
        let file = non_exec.join("driver");
        std::fs::write(&file, b"not-executable").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(
            non_exec.join("dim-plugin.json"),
            json!({"name": "non-exec", "code": {"runtime": "binary", "entry": "driver"}})
                .to_string(),
        )
        .unwrap();
        let reply = client
            .rpc("plugin.install", json!({"source": {"path": non_exec}}))
            .await;
        assert_eq!(app_error(&reply), "invalid_manifest", "{reply}");
    }

    drop(client);
    server.shutdown();
    server.join().await.expect("shutdown server");
    let _ = std::fs::remove_dir_all(&home);
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args
        .get(1)
        .is_some_and(|arg| arg.starts_with("fd:") || arg.starts_with("tcp:"))
    {
        return run_fixture_child(args);
    }

    type TestCase = (&'static str, fn() -> BoxFuture<'static, ()>);
    let tests: [TestCase; 4] = [
        ("binary_plugin_end_to_end_without_node_or_python", || {
            Box::pin(test_binary_plugin_end_to_end_without_node_or_python())
        }),
        ("binary_plugin_slot_replacement_uses_manifest_name", || {
            Box::pin(test_binary_plugin_slot_replacement_uses_manifest_name())
        }),
        ("binary_plugin_crash_recovery_and_circuit_breaker", || {
            Box::pin(test_binary_plugin_crash_recovery_and_circuit_breaker())
        }),
        (
            "binary_plugin_manifest_validation_rejects_invalid_configs",
            || Box::pin(test_binary_plugin_manifest_validation_rejects_invalid_configs()),
        ),
    ];

    let mut list_only = false;
    let mut exact = false;
    let mut filters = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--list" => list_only = true,
            "--exact" => exact = true,
            "--ignored" => {
                if list_only {
                    return std::process::ExitCode::SUCCESS;
                }
                println!(
                    "\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                );
                return std::process::ExitCode::SUCCESS;
            }
            "--nocapture" | "--include-ignored" | "--show-output" | "--quiet" | "-q" => {}
            "--format" | "--color" | "--test-threads" | "--skip" => {
                index += 1;
            }
            other if other.starts_with("--") => {}
            filter => filters.push(filter.to_owned()),
        }
        index += 1;
    }

    let selected: Vec<_> = tests
        .iter()
        .filter(|(name, _)| {
            filters.is_empty()
                || filters.iter().any(|filter| {
                    if exact {
                        *name == filter
                    } else {
                        name.contains(filter.as_str())
                    }
                })
        })
        .collect();

    if list_only {
        for (name, _) in &selected {
            println!("{name}: test");
        }
        return std::process::ExitCode::SUCCESS;
    }

    println!("\nrunning {} tests", selected.len());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("test tokio runtime");

    for (name, test) in &selected {
        runtime.block_on(test());
        println!("test {name} ... ok");
    }

    println!(
        "\ntest result: ok. {} passed; 0 failed; 0 ignored; 0 measured; {} filtered out\n",
        selected.len(),
        tests.len() - selected.len()
    );
    std::process::ExitCode::SUCCESS
}
