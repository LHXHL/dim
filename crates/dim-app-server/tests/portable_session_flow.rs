use dim_agent_capabilities::{
    adapters::EchoModel,
    defaults,
    history::HistoryRenderer,
    host::{
        HostFuture, ModelConnection, ModelDriver, ModelStream, ToolDriver, ToolExecutionContext,
    },
    tool_registry::definition,
};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, QueryOutput, QueryPage, QuerySelect, QuerySpec, SessionConfig,
    TimelineKey, TimelineReadScope, TimelineReadSegment, TimelineStore,
};
use dim_agent_types::MAX_PORTABLE_EVENT_BYTES;
use dim_agent_types::*;
use dim_app_server::{
    RunningServer, ServerConfig,
    protocol::{
        MAX_PORTABLE_ARCHIVE_BYTES, PORTABLE_ARCHIVE_VERSION, PortableSessionArchive,
        SessionExport, SessionExportResult, SessionImport, SessionImportResult,
    },
    serve,
    storage::{SessionStore, Title, TitleSource},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::{
    num::NonZeroU64,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(30);

struct CountingModel {
    calls: AtomicUsize,
    requests: Mutex<Vec<Arc<ModelRequest>>>,
}

impl CountingModel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Arc<ModelRequest>> {
        self.requests.lock().unwrap().clone()
    }
}

impl ModelDriver for CountingModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        EchoModel.invoke(request, connection, cancel)
    }
}

struct CountingRiskyTools {
    calls: AtomicUsize,
}

impl CountingRiskyTools {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ToolDriver for CountingRiskyTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            risk: Some("execute_process".into()),
            ..definition(
                "risky_op",
                "Run a risky operation requiring approval in ReadOnly mode.",
                json!({
                    "type": "object",
                    "required": ["note"],
                    "additionalProperties": false,
                    "properties": { "note": { "type": "string" } }
                }),
            )
        }]
    }

    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let note = call
                .input
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("missing");
            Ok(ToolResult::text(format!("risky_op_done:{note}")))
        })
    }
}

fn builder_with_counters(
    model: Arc<CountingModel>,
    tools: Arc<CountingRiskyTools>,
) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    defaults::tool_host(&mut builder, tools);
    builder
}

struct IsolatedHome {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    database: PathBuf,
}

impl IsolatedHome {
    fn new(prefix: &str) -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix(prefix);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let root = builder.tempdir().expect("isolated temp home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        let workspace = workspace.canonicalize().expect("canonical workspace");
        let database = root.path().join("dimcode.sqlite");
        Self {
            _root: root,
            workspace,
            database,
        }
    }

    fn cwd(&self) -> String {
        self.workspace.to_string_lossy().into_owned()
    }

    fn root_path(&self) -> &std::path::Path {
        self._root.path()
    }
}

async fn start_server_with(
    home: &IsolatedHome,
    model: Arc<CountingModel>,
    tools: Arc<CountingRiskyTools>,
    permission_policy: PermissionPolicy,
    extra: impl FnOnce(&mut AgentBuilder),
) -> RunningServer {
    let mut config = ServerConfig {
        database_path: Some(home.database.clone()),
        websocket_address: Some(([127, 0, 0, 1], 0).into()),
        ..ServerConfig::default()
    };
    config.session_defaults = SessionConfig {
        permission_policy,
        ..SessionConfig::default()
    };
    let mut builder = builder_with_counters(model, tools);
    extra(&mut builder);
    serve(builder, config).await.expect("start app server")
}

async fn start_server(
    home: &IsolatedHome,
    model: Arc<CountingModel>,
    tools: Arc<CountingRiskyTools>,
    permission_policy: PermissionPolicy,
) -> RunningServer {
    start_server_with(home, model, tools, permission_policy, |_| {}).await
}

async fn start_server_with_local_exec(
    home: &IsolatedHome,
    model: Arc<CountingModel>,
    permission_policy: PermissionPolicy,
    output_root: PathBuf,
) -> RunningServer {
    let target = home.root_path().join("target");
    std::fs::create_dir_all(&target).expect("target home dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))
            .expect("private target home dir");
    }
    let models = Arc::new(
        dim_agent_aimux::AimuxModels::from_config(
            serde_json::from_value(json!({
                "defaultModel": { "providerId": "local", "modelId": "mock" },
                "providers": [{
                    "id": "local",
                    "kind": "openai-compatible",
                    "baseUrl": "https://model.example/v1",
                    "models": [{
                        "id": "mock",
                        "contextWindow": 128000,
                        "maxOutputTokens": 4096,
                        "config": { "maxTokens": 64 }
                    }]
                }]
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let default_model = models.default_model().clone();
    let mut config = ServerConfig {
        model_catalog: Some(models),
        target_home: Some(target),
        websocket_address: None,
        ..ServerConfig::default()
    };
    #[cfg(windows)]
    {
        config.pipe_name = Some(format!(r"\\.\pipe\dim-portable-{}", uuid::Uuid::new_v4()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let socket_dir = home.root_path().join("s");
        std::fs::create_dir_all(&socket_dir).expect("socket dir");
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700))
            .expect("private socket dir");
        config.unix_path = Some(socket_dir.join("d.sock"));
    }
    config.session_defaults = SessionConfig {
        model: ModelSelection {
            provider_id: default_model.provider_id,
            model_id: default_model.model_id,
            capability_snapshot: None,
            config: None,
            metadata: None,
        },
        permission_policy,
        ..SessionConfig::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig {
            boundary: None,
            output_root,
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permission_rules::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    serve(builder, config).await.expect("start app server")
}

#[cfg(windows)]
type LocalStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type LocalStream = tokio::net::UnixStream;

struct LocalClient {
    io: tokio::io::BufReader<LocalStream>,
    next_id: u64,
}

impl LocalClient {
    async fn connect(server: &RunningServer) -> Self {
        #[cfg(windows)]
        let stream = {
            let pipe = server.pipe_name.as_deref().expect("pipe name");
            tokio::net::windows::named_pipe::ClientOptions::new()
                .open(pipe)
                .expect("connect named pipe")
        };
        #[cfg(unix)]
        let stream = {
            let path = server.unix_path.as_deref().expect("unix socket path");
            tokio::net::UnixStream::connect(path)
                .await
                .expect("connect unix socket")
        };
        let mut client = Self {
            io: tokio::io::BufReader::new(stream),
            next_id: 0,
        };
        client
            .call(
                "hello",
                json!({
                    "protocolVersion": 4,
                    "clientKind": "other",
                    "clientName": "portable-local-test"
                }),
            )
            .await
            .expect("local hello succeeds");
        client
    }

    async fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, Value> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        self.next_id += 1;
        let id = self.next_id;
        let mut frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap();
        frame.push(b'\n');
        self.io
            .get_mut()
            .write_all(&frame)
            .await
            .expect("write local frame");
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let mut line = String::new();
                let n = self.io.read_line(&mut line).await.expect("read local line");
                assert_ne!(n, 0, "local stream closed before reply to {method}");
                let value: Value = serde_json::from_str(&line).expect("json frame");
                if value.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(error) = value.get("error") {
                        return Err(error.clone());
                    }
                    return Ok(value["result"].clone());
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timeout waiting for local RPC response to {method}"))
    }
}

struct WsClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    notices: Vec<Value>,
    features: Vec<String>,
}

impl WsClient {
    async fn connect(server: &RunningServer) -> Self {
        let addr = server.websocket_address.expect("websocket address");
        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(32 * 1024 * 1024);
        ws_config.max_frame_size = Some(32 * 1024 * 1024);
        let (ws, _) = tokio_tungstenite::connect_async_with_config(
            format!("ws://{addr}/ws"),
            Some(ws_config),
            false,
        )
        .await
        .expect("connect websocket");
        let mut client = Self {
            ws,
            next_id: 0,
            notices: Vec::new(),
            features: Vec::new(),
        };
        let hello = client
            .call(
                "hello",
                json!({
                    "protocolVersion": 4,
                    "clientKind": "other",
                    "clientName": "portable-session-test",
                    "features": [
                        dim_agent_types::MCP_IDENTITY_FEATURE,
                        dim_agent_types::APPROVAL_TOOL_FEATURE
                    ]
                }),
            )
            .await
            .expect("hello succeeds");
        client.features = hello["features"]
            .as_array()
            .expect("hello features")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        client
    }

    async fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, Value> {
        self.next_id += 1;
        let id = self.next_id;
        let frame = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap();
        self.ws
            .send(Message::Text(frame.into()))
            .await
            .expect("send frame");
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let message = self.ws.next().await.expect("ws open").expect("ws frame");
                let Message::Text(text) = message else {
                    continue;
                };
                let value: Value = serde_json::from_str(&text).expect("json frame");
                if value.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(error) = value.get("error") {
                        return Err(error.clone());
                    }
                    return Ok(value["result"].clone());
                }
                self.notices.push(value);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timeout waiting for RPC response to {method}"))
    }

    async fn wait_notice(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        if let Some(pos) = self.notices.iter().position(&predicate) {
            return self.notices.remove(pos);
        }
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let message = self.ws.next().await.expect("ws open").expect("ws frame");
                let Message::Text(text) = message else {
                    continue;
                };
                let value: Value = serde_json::from_str(&text).expect("json frame");
                if predicate(&value) {
                    return value;
                }
                self.notices.push(value);
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timeout waiting for notice; received notices: {:?}",
                self.notices
            )
        })
    }
}

async fn read_stored_main_events(server: &RunningServer, session_id: &str) -> Vec<AgentEvent> {
    let store = server.service::<SessionStore>().expect("session store");
    let timeline = store.timeline_store();
    let head = timeline
        .head(&TimelineKey {
            session_id: session_id.to_owned(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        })
        .await
        .expect("head");
    if head == 0 {
        return Vec::new();
    }
    let scope = TimelineReadScope {
        key: TimelineKey {
            session_id: session_id.to_owned(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        },
        through: head,
        segments: vec![TimelineReadSegment {
            branch_id: ROOT_BRANCH_ID.to_owned(),
            from: 1,
            through: head,
            stored_through: head,
            tail: Vec::new(),
        }],
    };
    let query = QuerySpec {
        filter: None,
        select: QuerySelect::Events,
        group_by: Vec::new(),
        pick: None,
        order_by: Vec::new(),
    };
    let mut after = None;
    let mut events = Vec::new();
    loop {
        let page = QueryPage {
            limit: NonZeroU64::new(512).unwrap(),
            after,
        };
        let reply = timeline.query(&scope, &query, Some(&page)).await.unwrap();
        let QueryOutput::Events { events: rows } = reply.result else {
            unreachable!();
        };
        events.extend(rows.into_iter().map(|row| (*row.event).clone()));
        after = reply.next;
        if after.is_none() {
            break;
        }
    }
    events
}

#[tokio::test]
async fn portable_round_trip_full_and_truncated_through_seq_across_isolated_homes() {
    let home_a = IsolatedHome::new("dim-portable-src-");
    let src_model = CountingModel::new();
    let src_tools = CountingRiskyTools::new();
    let server_a = start_server(
        &home_a,
        src_model.clone(),
        src_tools.clone(),
        PermissionPolicy {
            preset: PermissionPreset::WorkspaceWrite,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
        },
    )
    .await;

    let mut client_a = WsClient::connect(&server_a).await;
    assert!(client_a.features.iter().any(|f| f == "session.export"));
    assert!(client_a.features.iter().any(|f| f == "session.import"));

    let created = client_a
        .call(
            "session.create",
            json!({
                "cwd": home_a.cwd(),
                "interactive": true,
                "tools": ["risky_op"]
            }),
        )
        .await
        .expect("create source session");
    let source_sid = created["sessionId"].as_str().unwrap().to_owned();

    client_a
        .call("session.attach", json!({ "sessionId": source_sid }))
        .await
        .expect("attach source session");

    let store_a = server_a.service::<SessionStore>().unwrap();
    store_a
        .set_title(
            &source_sid,
            0,
            Some(Title {
                text: "Portable Round-Trip".into(),
                source: TitleSource::Manual,
            }),
        )
        .await
        .expect("set source title");

    client_a
        .call(
            "session.submit",
            json!({
                "sessionId": source_sid,
                "branchId": "main",
                "text": "tool:risky_op {\"note\":\"turn-one\"}"
            }),
        )
        .await
        .expect("submit turn 1");

    let approval_notice = client_a
        .wait_notice(|notice| {
            notice.get("method").and_then(Value::as_str) == Some("approval.request")
                && notice["params"]["sessionId"].as_str() == Some(source_sid.as_str())
        })
        .await;
    let approval_id = approval_notice["params"]["requestId"]
        .as_str()
        .expect("approval requestId")
        .to_owned();

    let mid_approval_export_err = client_a
        .call("session.export", json!({ "sessionId": source_sid }))
        .await
        .unwrap_err();
    assert_eq!(mid_approval_export_err["code"], json!(-32602));

    client_a
        .call(
            "approval.respond",
            json!({
                "sessionId": source_sid,
                "branchId": "main",
                "requestId": approval_id,
                "decision": "allow"
            }),
        )
        .await
        .expect("approve risky_op");

    let idle_turn1 = client_a
        .call(
            "session.idle",
            json!({ "sessionId": source_sid, "branchId": "main" }),
        )
        .await
        .expect("turn 1 idle");
    let turn1_head = idle_turn1["sequence"].as_u64().expect("turn 1 head seq");
    assert_eq!(src_tools.count(), 1);
    assert_eq!(src_model.count(), 2);

    let unsafe_cut_err = client_a
        .call(
            "session.export",
            json!({ "sessionId": source_sid, "throughSeq": turn1_head - 2 }),
        )
        .await
        .unwrap_err();
    assert_eq!(unsafe_cut_err["code"], json!(-32602));

    client_a
        .call(
            "session.submit",
            json!({
                "sessionId": source_sid,
                "branchId": "main",
                "text": "second turn prompt"
            }),
        )
        .await
        .expect("submit turn 2");
    let idle_turn2 = client_a
        .call(
            "session.idle",
            json!({ "sessionId": source_sid, "branchId": "main" }),
        )
        .await
        .expect("turn 2 idle");
    let full_head = idle_turn2["sequence"].as_u64().expect("turn 2 head seq");
    assert!(full_head > turn1_head);
    assert_eq!(src_tools.count(), 1);
    assert_eq!(src_model.count(), 3);

    let exported_full_raw = client_a
        .call("session.export", json!({ "sessionId": source_sid }))
        .await
        .expect("export full");
    let exported_full: SessionExportResult =
        serde_json::from_value(exported_full_raw).expect("decode full export");
    assert_eq!(
        exported_full.archive.format_version,
        PORTABLE_ARCHIVE_VERSION
    );
    assert_eq!(
        exported_full.archive.title.as_deref(),
        Some("Portable Round-Trip")
    );
    assert_eq!(
        exported_full.archive.source_session_id.as_deref(),
        Some(source_sid.as_str())
    );
    assert_eq!(
        exported_full.archive.source_branch_id.as_deref(),
        Some("main")
    );
    assert_eq!(exported_full.archive.cut_seq, Some(full_head));
    assert!(exported_full.archive.exported_at_ms.is_some());
    assert!(
        exported_full
            .archive
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ApprovalRequest(_)))
    );
    assert!(
        exported_full
            .archive
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ApprovalRespond(_)))
    );
    assert!(
        exported_full
            .archive
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolResult(_)))
    );
    assert!(exported_full.archive.events.iter().all(|e| match &e.kind {
        EventKind::PermissionChanged(_) => false,
        EventKind::Extension(ext) => !matches!(
            ext.domain(),
            "host-config" | "prompt-state" | "context-usage"
        ),
        _ => true,
    }));

    let future_err = client_a
        .call(
            "session.export",
            json!({ "sessionId": source_sid, "throughSeq": full_head + 5 }),
        )
        .await
        .unwrap_err();
    assert_eq!(future_err["code"], json!(-32602));

    let helper_export = server_a
        .export_session(SessionExport {
            session_id: source_sid.clone(),
            branch_id: None,
            through_seq: None,
        })
        .await
        .expect("library export helper");
    assert_eq!(helper_export.archive.events, exported_full.archive.events);

    let exported_cut_raw = client_a
        .call(
            "session.export",
            json!({ "sessionId": source_sid, "throughSeq": turn1_head }),
        )
        .await
        .expect("export truncated");
    let exported_cut: SessionExportResult =
        serde_json::from_value(exported_cut_raw).expect("decode truncated export");
    assert_eq!(exported_cut.archive.cut_seq, Some(turn1_head));
    assert!(exported_cut.archive.events.len() < exported_full.archive.events.len());
    assert!(!exported_cut.archive.events.iter().any(|e| {
        matches!(&e.kind, EventKind::InputMessage(data) if data
            .user
            .as_ref()
            .is_some_and(|u| u.content.iter().any(|b| b.text() == Some("second turn prompt"))))
    }));

    let home_b = IsolatedHome::new("dim-portable-dst-");
    let dst_model = CountingModel::new();
    let dst_tools = CountingRiskyTools::new();
    let server_b = start_server(
        &home_b,
        dst_model.clone(),
        dst_tools.clone(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_b = WsClient::connect(&server_b).await;

    let import_raw = client_b
        .call(
            "session.import",
            json!({
                "cwd": home_b.cwd(),
                "archive": exported_full.archive,
            }),
        )
        .await
        .expect("import full archive");
    let imported: SessionImportResult =
        serde_json::from_value(import_raw).expect("decode import result");
    assert_ne!(imported.session_id, source_sid);
    assert_eq!(
        imported.imported_events,
        exported_full.archive.events.len() as u64
    );
    assert_eq!(imported.sequence, imported.imported_events + 1);

    assert_eq!(dst_model.count(), 0);
    assert_eq!(dst_tools.count(), 0);
    assert!(
        server_b
            .agent()
            .unwrap()
            .get_session(&imported.session_id)
            .is_none(),
        "session.import must create the Session silently without loading it"
    );

    let stored_events = read_stored_main_events(&server_b, &imported.session_id).await;
    assert_eq!(stored_events.len(), exported_full.archive.events.len() + 1);
    assert_eq!(
        &stored_events[..exported_full.archive.events.len()],
        exported_full.archive.events.as_slice()
    );
    match &stored_events.last().unwrap().kind {
        EventKind::Extension(ext) => {
            assert_eq!(ext.key(), "import/imported");
            assert_eq!(ext.data()["sourceSessionId"], json!(source_sid));
            assert_eq!(ext.data()["sourceBranchId"], json!("main"));
            assert_eq!(ext.data()["cutSeq"], json!(full_head));
        }
        other => panic!("expected import/imported provenance, got {other:?}"),
    }

    let attached = client_b
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach imported session");
    assert_eq!(attached["title"].as_str(), Some("Portable Round-Trip"));
    assert_eq!(dst_model.count(), 0);
    assert_eq!(dst_tools.count(), 0);

    client_b
        .call(
            "session.submit",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "text": "third turn after import"
            }),
        )
        .await
        .expect("submit turn 3 on imported session");
    client_b
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("turn 3 idle");
    assert_eq!(dst_model.count(), 1);
    assert_eq!(dst_tools.count(), 0);

    let recorded_requests = dst_model.requests();
    assert_eq!(recorded_requests.len(), 1);
    let rendered = serde_json::to_string(&recorded_requests[0].messages).unwrap();
    assert!(rendered.contains("risky_op_done:turn-one"), "{rendered}");
    assert!(rendered.contains("second turn prompt"), "{rendered}");
    assert!(rendered.contains("third turn after import"), "{rendered}");

    let imported_cut = server_b
        .import_session(SessionImport {
            cwd: home_b.cwd(),
            archive: exported_cut.archive.clone(),
            model: None,
            system_prompt: None,
            tools: None,
            permission_policy: None,
            agent_id: None,
            interactive: None,
            origin: None,
            language: None,
            tool_mode: None,
            title: Some("Truncated Import".into()),
            import_key: None,
            launch_key: None,
        })
        .await
        .expect("import truncated via library helper");
    let stored_cut = read_stored_main_events(&server_b, &imported_cut.session_id).await;
    assert_eq!(stored_cut.len(), exported_cut.archive.events.len() + 1);
    assert_eq!(
        &stored_cut[..exported_cut.archive.events.len()],
        exported_cut.archive.events.as_slice()
    );
    assert_eq!(dst_tools.count(), 0);

    client_b
        .call(
            "session.submit",
            json!({
                "sessionId": imported_cut.session_id,
                "branchId": "main",
                "text": "alternate turn 2"
            }),
        )
        .await
        .expect("submit alternate turn 2");
    client_b
        .call(
            "session.idle",
            json!({ "sessionId": imported_cut.session_id, "branchId": "main" }),
        )
        .await
        .expect("alternate turn 2 idle");
    assert_eq!(dst_model.count(), 2);
    assert_eq!(dst_tools.count(), 0);
    let alt_rendered = serde_json::to_string(&dst_model.requests()[1].messages).unwrap();
    assert!(alt_rendered.contains("risky_op_done:turn-one"));
    assert!(!alt_rendered.contains("second turn prompt"));
    assert!(alt_rendered.contains("alternate turn 2"));

    server_b.shutdown();
    server_b.join().await.unwrap();
    server_a.shutdown();
    server_a.join().await.unwrap();
}

#[tokio::test]
async fn export_is_read_only_does_not_load_idle_sessions_and_supports_child_branches() {
    let home = IsolatedHome::new("dim-portable-idle-");
    let model_1 = CountingModel::new();
    let tools_1 = CountingRiskyTools::new();
    let server_1 = start_server(
        &home,
        model_1.clone(),
        tools_1.clone(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_1 = WsClient::connect(&server_1).await;

    let created = client_1
        .call("session.create", json!({ "cwd": home.cwd() }))
        .await
        .unwrap();
    let sid = created["sessionId"].as_str().unwrap().to_owned();
    client_1
        .call("session.attach", json!({ "sessionId": sid }))
        .await
        .unwrap();
    client_1
        .call(
            "session.submit",
            json!({ "sessionId": sid, "branchId": "main", "text": "root turn" }),
        )
        .await
        .unwrap();
    let root_idle = client_1
        .call(
            "session.idle",
            json!({ "sessionId": sid, "branchId": "main" }),
        )
        .await
        .unwrap();
    let root_head = root_idle["sequence"].as_u64().unwrap();

    let branch_created = client_1
        .call(
            "session.branch_create",
            json!({
                "sessionId": sid,
                "parentBranchId": "main",
                "at": root_head,
                "prompt": "child branch turn"
            }),
        )
        .await
        .unwrap();
    let child_branch = branch_created["branch"]["branchId"]
        .as_str()
        .expect("branch.branchId")
        .to_owned();
    client_1
        .call(
            "session.idle",
            json!({ "sessionId": sid, "branchId": child_branch }),
        )
        .await
        .unwrap();

    drop(client_1);
    server_1.shutdown();
    server_1.join().await.unwrap();

    let model_2 = CountingModel::new();
    let tools_2 = CountingRiskyTools::new();
    let server_2 = start_server(
        &home,
        model_2.clone(),
        tools_2.clone(),
        PermissionPolicy::default(),
    )
    .await;
    assert!(
        server_2.agent().unwrap().get_session(&sid).is_none(),
        "session must start unloaded after restart"
    );

    let mut client_2 = WsClient::connect(&server_2).await;

    let exported_main: SessionExportResult = serde_json::from_value(
        client_2
            .call("session.export", json!({ "sessionId": sid }))
            .await
            .expect("export unloaded main branch"),
    )
    .unwrap();
    assert_eq!(
        exported_main.archive.source_branch_id.as_deref(),
        Some("main")
    );
    assert!(!exported_main.archive.events.is_empty());

    let exported_child: SessionExportResult = serde_json::from_value(
        client_2
            .call(
                "session.export",
                json!({ "sessionId": sid, "branchId": child_branch }),
            )
            .await
            .expect("export unloaded child branch"),
    )
    .unwrap();
    assert_eq!(
        exported_child.archive.source_branch_id.as_deref(),
        Some(child_branch.as_str())
    );
    assert!(
        exported_child.archive.events.iter().any(|e| {
            matches!(&e.kind, EventKind::InputMessage(data) if data
                .user
                .as_ref()
                .is_some_and(|u| u.content.iter().any(|b| b.text() == Some("child branch turn"))))
        }),
        "child branch export must include child branch events"
    );

    assert!(
        server_2.agent().unwrap().get_session(&sid).is_none(),
        "session.export must never load or pin an idle Session"
    );
    assert_eq!(model_2.count(), 0);
    assert_eq!(tools_2.count(), 0);

    let home_dst = IsolatedHome::new("dim-portable-child-dst-");
    let dst_model = CountingModel::new();
    let dst_tools = CountingRiskyTools::new();
    let server_dst = start_server(
        &home_dst,
        dst_model.clone(),
        dst_tools.clone(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_dst = WsClient::connect(&server_dst).await;

    let imported: SessionImportResult = serde_json::from_value(
        client_dst
            .call(
                "session.import",
                json!({
                    "cwd": home_dst.cwd(),
                    "archive": exported_child.archive,
                }),
            )
            .await
            .expect("import flattened child branch archive"),
    )
    .unwrap();
    client_dst
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach imported child archive");
    client_dst
        .call(
            "session.submit",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "text": "after child import"
            }),
        )
        .await
        .expect("submit follow-up on imported child archive");
    client_dst
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert_eq!(dst_model.count(), 1);
    let rendered = serde_json::to_string(&dst_model.requests()[0].messages).unwrap();
    assert!(rendered.contains("root turn"));
    assert!(rendered.contains("child branch turn"));
    assert!(rendered.contains("after child import"));

    server_dst.shutdown();
    server_dst.join().await.unwrap();
    server_2.shutdown();
    server_2.join().await.unwrap();
}

#[tokio::test]
async fn import_rejects_invalid_archives_and_forbids_permission_escalation() {
    let home = IsolatedHome::new("dim-portable-neg-");
    let model = CountingModel::new();
    let tools = CountingRiskyTools::new();
    let host_policy = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        allowed_tools: Vec::new(),
        disallowed_tools: vec!["forbidden_tool".into()],
    };
    let server = start_server(&home, model, tools, host_policy).await;
    let mut client = WsClient::connect(&server).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": { "formatVersion": 99, "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![
                        mk_event("e1", 1, EventKind::InputMessage(InputMessageData::text("a", Some(InputMode::Append)))),
                        mk_event("e2", 3, EventKind::InputMessage(InputMessageData::text("b", Some(InputMode::Append)))),
                    ],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let huge = "x".repeat(MAX_PORTABLE_EVENT_BYTES + 2048);
    let huge_input = InputMessageData::text(huge, Some(InputMode::Append));
    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![mk_event("big-1", 1, EventKind::InputMessage(huge_input))],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": { "formatVersion": 1, "teamId": "team-1", "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "workspaceId": "ws-1",
                "archive": { "formatVersion": 1, "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![mk_event(
                        "tr-1",
                        1,
                        EventKind::ToolResult(ToolResultData {
                            turn_id: "t1".into(),
                            request_id: "r1".into(),
                            call_event_id: None,
                            results: vec![ToolCallResult {
                                call_id: "missing-call".into(),
                                result: ToolResult::text("orphan"),
                            }],
                        }),
                    )],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![mk_event(
                        "tc-1",
                        1,
                        EventKind::ToolCall(ToolCallData {
                            turn_id: "t1".into(),
                            request_id: "r1".into(),
                            calls: vec![ToolCall {
                                id: "open-call".into(),
                                name: "risky_op".into(),
                                input: Map::new(),
                            }],
                        }),
                    )],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![mk_event(
                        "perm-1",
                        1,
                        EventKind::PermissionChanged(PermissionChangedData {
                            policy: PermissionPolicy {
                                preset: PermissionPreset::FullAccess,
                                allowed_tools: vec![],
                                disallowed_tools: vec![],
                            },
                        }),
                    )],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["data"]["appError"], json!("permission_escalation"));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "archive": PortableSessionArchive {
                    format_version: 1,
                    title: None,
                    source_session_id: None,
                    source_branch_id: None,
                    cut_seq: None,
                    exported_at_ms: None,
                    events: vec![mk_event(
                        "hc-1",
                        1,
                        EventKind::Extension(
                            ExtensionEvent::new("host-config", "updated", json!({})).unwrap(),
                        ),
                    )],
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["data"]["appError"], json!("permission_escalation"));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "permissionPolicy": {
                    "preset": "full-access",
                    "allowedTools": [],
                    "disallowedTools": ["forbidden_tool"]
                },
                "archive": { "formatVersion": 1, "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["data"]["appError"], json!("permission_escalation"));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "permissionPolicy": {
                    "preset": "read-only",
                    "allowedTools": [],
                    "disallowedTools": []
                },
                "archive": { "formatVersion": 1, "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["data"]["appError"], json!("permission_escalation"));

    let summaries = client.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(summaries.as_array().unwrap().len(), 0);

    let ok = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "permissionPolicy": {
                    "preset": "read-only",
                    "allowedTools": [],
                    "disallowedTools": ["forbidden_tool", "risky_op"]
                },
                "archive": { "formatVersion": 1, "events": [] }
            }),
        )
        .await
        .expect("narrowing permissionPolicy succeeds");
    assert!(!ok["sessionId"].as_str().unwrap().is_empty());

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn import_idempotency_key_deduplicates_retries_and_rejects_conflicts() {
    let home = IsolatedHome::new("dim-portable-idem-");
    let model = CountingModel::new();
    let tools = CountingRiskyTools::new();
    let server = start_server(&home, model, tools, PermissionPolicy::default()).await;
    let mut client = WsClient::connect(&server).await;

    let archive = PortableSessionArchive {
        format_version: 1,
        title: Some("Idempotent Archive".into()),
        source_session_id: Some("origin-1".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(1),
        exported_at_ms: Some(1_700_000_000_000),
        events: vec![AgentEvent {
            id: "ev-append-1".into(),
            sequence: 1,
            create_at: 1_700_000_000_001,
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(InputMessageData::text(
                "context note",
                Some(InputMode::Append),
            )),
        }],
    };

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "importKey": "k-both",
                "launchKey": "k-both",
                "archive": archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "importKey": "key-clean",
                "archive": { "formatVersion": 2, "events": [] }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err["code"], json!(-32602));

    let first: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "key-clean",
                    "archive": archive
                }),
            )
            .await
            .expect("first import"),
    )
    .unwrap();
    assert_eq!(first.sequence, 2);

    let retry: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "key-clean",
                    "archive": archive
                }),
            )
            .await
            .expect("idempotent retry"),
    )
    .unwrap();
    assert_eq!(retry, first);
    assert!(
        server
            .agent()
            .unwrap()
            .get_session(&first.session_id)
            .is_none(),
        "idempotent retry must not load the Session"
    );

    client
        .call("session.attach", json!({ "sessionId": first.session_id }))
        .await
        .expect("attach imported session");
    client
        .call(
            "session.submit",
            json!({
                "sessionId": first.session_id,
                "branchId": "main",
                "text": "advance head after import"
            }),
        )
        .await
        .expect("submit follow-up turn");
    let idle_after = client
        .call(
            "session.idle",
            json!({ "sessionId": first.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert!(
        idle_after["sequence"].as_u64().unwrap() > first.sequence,
        "follow-up turn must advance live branch head beyond original import sequence"
    );

    let after_turn_retry: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "key-clean",
                    "archive": archive
                }),
            )
            .await
            .expect("idempotent retry after follow-up turn"),
    )
    .unwrap();
    assert_eq!(
        after_turn_retry, first,
        "keyed replay must return original creation receipt after later turns"
    );

    let conflict = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "importKey": "key-clean",
                "title": "Different Title",
                "archive": archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        conflict["data"]["appError"],
        json!("session_launch_conflict")
    );

    let second: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "launchKey": "launch-key-2",
                    "archive": archive
                }),
            )
            .await
            .expect("import with launchKey"),
    )
    .unwrap();
    assert_ne!(second.session_id, first.session_id);

    let second_retry: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "launchKey": "launch-key-2",
                    "archive": archive
                }),
            )
            .await
            .expect("retry with launchKey"),
    )
    .unwrap();
    assert_eq!(second_retry, second);

    let summaries = client.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(
        summaries.as_array().unwrap().len(),
        2,
        "retries must never create duplicate sessions"
    );

    client
        .call("session.delete", json!({ "sessionId": second.session_id }))
        .await
        .expect("delete second session");
    let closed_err = client
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "launchKey": "launch-key-2",
                "archive": archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(closed_err["data"]["appError"], json!("session_closed"));
    assert_eq!(closed_err["data"]["sessionId"], json!(second.session_id));

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let restarted = start_server(
        &home,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_restarted = WsClient::connect(&restarted).await;

    let after_restart_retry: SessionImportResult = serde_json::from_value(
        client_restarted
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "key-clean",
                    "archive": archive
                }),
            )
            .await
            .expect("idempotent retry after server restart"),
    )
    .unwrap();
    assert_eq!(
        after_restart_retry, first,
        "keyed replay must return original creation receipt across daemon restart"
    );

    let restart_conflict = client_restarted
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "importKey": "key-clean",
                "title": "Post-Restart Conflict",
                "archive": archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        restart_conflict["data"]["appError"],
        json!("session_launch_conflict")
    );

    let restart_closed = client_restarted
        .call(
            "session.import",
            json!({
                "cwd": home.cwd(),
                "launchKey": "launch-key-2",
                "archive": archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(restart_closed["data"]["appError"], json!("session_closed"));
    assert_eq!(
        restart_closed["data"]["sessionId"],
        json!(second.session_id)
    );

    restarted.shutdown();
    restarted.join().await.unwrap();
}

#[tokio::test]
async fn export_enforces_transferable_archive_size_and_keeps_connection_usable() {
    let home = IsolatedHome::new("dim-portable-size-");
    let server = start_server(
        &home,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client = WsClient::connect(&server).await;

    let created = client
        .call("session.create", json!({ "cwd": home.cwd() }))
        .await
        .expect("create session");
    let sid = created["sessionId"].as_str().unwrap().to_owned();

    let chunk = "a".repeat(4_500_000);
    let mut first_seq = 0u64;
    for index in 0..4 {
        let submitted = client
            .call(
                "session.submit",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "mode": "append",
                    "text": format!("{index}:{chunk}")
                }),
            )
            .await
            .expect("submit large append note");
        if index == 0 {
            first_seq = submitted["event"]["sequence"].as_u64().unwrap();
        }
    }

    let too_large = client
        .call("session.export", json!({ "sessionId": sid }))
        .await
        .unwrap_err();
    assert_eq!(too_large["data"]["appError"], json!("archive_too_large"));
    assert!(
        too_large["message"]
            .as_str()
            .unwrap()
            .contains(&MAX_PORTABLE_ARCHIVE_BYTES.to_string()),
        "{too_large}"
    );

    let ping = client
        .call("daemon.ping", json!({}))
        .await
        .expect("connection remains usable after archive_too_large");
    assert!(ping.is_object());

    let bounded: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({ "sessionId": sid, "throughSeq": first_seq }),
            )
            .await
            .expect("narrowed throughSeq export succeeds on same connection"),
    )
    .unwrap();
    assert_eq!(bounded.archive.cut_seq, Some(first_seq));
    assert!(!bounded.archive.events.is_empty());

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn file_backed_attachments_are_rejected_on_both_export_and_import() {
    let home_a = IsolatedHome::new("dim-portable-att-src-");
    let server_a = start_server_with(
        &home_a,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
        dim_agent_attachments::install,
    )
    .await;
    let mut client_a = WsClient::connect(&server_a).await;

    let created = client_a
        .call("session.create", json!({ "cwd": home_a.cwd() }))
        .await
        .expect("create session");
    let sid = created["sessionId"].as_str().unwrap().to_owned();
    client_a
        .call("session.attach", json!({ "sessionId": sid }))
        .await
        .expect("attach session");

    client_a
        .call(
            "session.submit",
            json!({ "sessionId": sid, "branchId": "main", "text": "plain turn one" }),
        )
        .await
        .expect("submit turn 1");
    let turn1_head = client_a
        .call(
            "session.idle",
            json!({ "sessionId": sid, "branchId": "main" }),
        )
        .await
        .expect("turn 1 idle")["sequence"]
        .as_u64()
        .unwrap();

    let uploaded = client_a
        .call(
            "attachment.put",
            json!({ "sessionId": sid, "text": "secret-attachment-body" }),
        )
        .await
        .expect("upload attachment");
    let file_id = uploaded["attachmentId"].as_str().unwrap().to_owned();
    client_a
        .call(
            "session.submit",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "user": {
                    "content": [{
                        "type": "attachment",
                        "fileId": file_id,
                        "name": "paste.txt",
                        "bytes": 22,
                        "text": "[paste.txt]"
                    }]
                }
            }),
        )
        .await
        .expect("submit attachment turn");
    client_a
        .call(
            "session.idle",
            json!({ "sessionId": sid, "branchId": "main" }),
        )
        .await
        .expect("turn 2 idle");

    let before_att: SessionExportResult = serde_json::from_value(
        client_a
            .call(
                "session.export",
                json!({ "sessionId": sid, "throughSeq": turn1_head }),
            )
            .await
            .expect("prefix before attachment exports cleanly"),
    )
    .unwrap();
    assert_eq!(before_att.archive.cut_seq, Some(turn1_head));

    let full_err = client_a
        .call("session.export", json!({ "sessionId": sid }))
        .await
        .unwrap_err();
    assert_eq!(
        full_err["data"]["appError"],
        json!("unsupported_file_reference")
    );

    let home_b = IsolatedHome::new("dim-portable-att-dst-");
    let server_b = start_server(
        &home_b,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_b = WsClient::connect(&server_b).await;

    let bad_archive = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: Some(sid.clone()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(1),
        exported_at_ms: Some(1_700_000_000_000),
        events: vec![AgentEvent {
            id: "att-in-1".into(),
            sequence: 1,
            create_at: 1_700_000_000_001,
            tags: None,
            parent_call_id: None,
            kind: EventKind::InputMessage(InputMessageData {
                submission_id: None,
                user: Some(UserInput {
                    content: vec![ContentBlock::Attachment {
                        text: "[paste.txt]".into(),
                        file_id,
                        name: "paste.txt".into(),
                        media_type: Some("text/plain".into()),
                        bytes: 22,
                    }],
                }),
                blocks: Vec::new(),
                mode: Some(InputMode::Append),
                web_search: None,
                handover: None,
                references: Vec::new(),
                origin: None,
            }),
        }],
    };
    let import_err = client_b
        .call(
            "session.import",
            json!({
                "cwd": home_b.cwd(),
                "importKey": "att-reuse-key",
                "archive": bad_archive
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        import_err["data"]["appError"],
        json!("unsupported_file_reference")
    );
    let summaries = client_b.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(summaries.as_array().unwrap().len(), 0);

    let valid_import = client_b
        .call(
            "session.import",
            json!({
                "cwd": home_b.cwd(),
                "importKey": "att-reuse-key",
                "archive": before_att.archive
            }),
        )
        .await
        .expect("rejected attachment import must not poison importKey");
    assert!(!valid_import["sessionId"].as_str().unwrap().is_empty());

    server_b.shutdown();
    server_b.join().await.unwrap();
    server_a.shutdown();
    server_a.join().await.unwrap();
}

#[tokio::test]
async fn compaction_rest_point_and_tool_batch_pairing_are_enforced_before_key_reservation() {
    let home = IsolatedHome::new("dim-portable-guards-");
    let model = CountingModel::new();
    let tools = CountingRiskyTools::new();
    let server = start_server(&home, model.clone(), tools, PermissionPolicy::default()).await;
    let mut client = WsClient::connect(&server).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };
    let mk_call = |id: &str| ToolCall {
        id: id.into(),
        name: "risky_op".into(),
        input: Map::new(),
    };
    let mk_result = |call_id: &str| ToolCallResult {
        call_id: call_id.into(),
        result: ToolResult::text("ok"),
    };

    let rejected_archives = [
        mk_archive(vec![mk_event(
            "cmp-only",
            1,
            EventKind::ContextCompact(ContextCompactData {}),
        )]),
        mk_archive(vec![
            mk_event(
                "cs-1",
                1,
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    through: 1,
                    trigger: CompactionTrigger::Threshold,
                    strategy: "summary".into(),
                }),
            ),
            mk_event(
                "cs-2",
                2,
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    through: 2,
                    trigger: CompactionTrigger::Threshold,
                    strategy: "summary".into(),
                }),
            ),
            mk_event(
                "cr-1",
                3,
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    start: Some(2),
                    through: 2,
                    outcome: ContextCompactionResult::Cancelled {
                        reason: "cancelled".into(),
                    },
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "tc-1",
                1,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            mk_event(
                "tc-2",
                2,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-b")],
                }),
            ),
            mk_event(
                "tr-1",
                3,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-2".into()),
                    results: vec![mk_result("call-a")],
                }),
            ),
            mk_event(
                "tr-2",
                4,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-1".into()),
                    results: vec![mk_result("call-b")],
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "tc-1",
                1,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            mk_event(
                "tc-2",
                2,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            mk_event(
                "tr-1",
                3,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-1".into()),
                    results: vec![mk_result("call-a")],
                }),
            ),
        ]),
    ];

    for bad_archive in rejected_archives {
        let err = client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "guard-key",
                    "archive": bad_archive
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["code"], json!(-32602));
    }

    let summaries = client.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(summaries.as_array().unwrap().len(), 0);

    let pre_start_cancelled = mk_archive(vec![
        mk_event("cmp-1", 1, EventKind::ContextCompact(ContextCompactData {})),
        mk_event(
            "cr-1",
            2,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                start: None,
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "cancelled before start".into(),
                },
            }),
        ),
    ]);
    let imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "guard-key",
                    "archive": pre_start_cancelled
                }),
            )
            .await
            .expect("valid pre-start compaction cancellation succeeds with reused key"),
    )
    .unwrap();
    assert_eq!(imported.sequence, 3);

    client
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach imported compaction session");
    let after_attach = read_stored_main_events(&server, &imported.session_id).await;
    let appended_on_attach: Vec<&str> = after_attach[3..]
        .iter()
        .map(|event| event.kind.key())
        .collect();
    assert!(
        !appended_on_attach.iter().any(|kind| matches!(
            *kind,
            "context/compaction"
                | "turn/end"
                | "approval/cancelled"
                | "step/tool-result"
                | "step/model-output-end"
                | "exec/ended"
                | "input/deleted"
        )),
        "opening a valid imported archive must append zero historical settlement events: {appended_on_attach:?}"
    );
    assert_eq!(model.count(), 0);

    client
        .call(
            "session.submit",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "text": "turn after settled compaction"
            }),
        )
        .await
        .expect("submit follow-up turn");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert_eq!(model.count(), 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn declined_withdrawal_attachment_candidate_is_rejected_on_export_and_import() {
    let home_a = IsolatedHome::new("dim-portable-steer-att-src-");
    let server_a = start_server_with(
        &home_a,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
        dim_agent_attachments::install,
    )
    .await;
    let mut client_a = WsClient::connect(&server_a).await;

    let created = client_a
        .call("session.create", json!({ "cwd": home_a.cwd() }))
        .await
        .expect("create session");
    let sid = created["sessionId"].as_str().unwrap().to_owned();
    client_a
        .call("session.attach", json!({ "sessionId": sid }))
        .await
        .expect("attach session");

    let submitted = client_a
        .call(
            "session.submit",
            json!({ "sessionId": sid, "branchId": "main", "text": "already consumed text" }),
        )
        .await
        .expect("submit turn 1");
    let consumed_input_id = submitted["event"]["id"].as_str().unwrap().to_owned();
    let turn1_head = client_a
        .call(
            "session.idle",
            json!({ "sessionId": sid, "branchId": "main" }),
        )
        .await
        .expect("turn 1 idle")["sequence"]
        .as_u64()
        .unwrap();

    let uploaded = client_a
        .call(
            "attachment.put",
            json!({ "sessionId": sid, "text": "declined-steer-attachment-body" }),
        )
        .await
        .expect("upload attachment");
    let file_id = uploaded["attachmentId"].as_str().unwrap().to_owned();

    let withdraw_reply = client_a
        .call(
            "session.input.withdraw",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "inputId": consumed_input_id,
                "steer": {
                    "content": [{
                        "type": "attachment",
                        "fileId": file_id,
                        "name": "replacement.txt",
                        "bytes": 30,
                        "text": "[replacement.txt]"
                    }]
                }
            }),
        )
        .await
        .expect("withdraw consumed input with attachment replacement");
    assert_eq!(withdraw_reply["status"], json!("notHeld"));

    let stored_events = read_stored_main_events(&server_a, &sid).await;
    assert!(
        stored_events
            .iter()
            .any(|event| event.kind.key() == "attachments/steer-candidate"),
        "declined withdrawal replacement must have written attachments/steer-candidate"
    );

    let full_err = client_a
        .call("session.export", json!({ "sessionId": sid }))
        .await
        .unwrap_err();
    assert_eq!(
        full_err["data"]["appError"],
        json!("unsupported_file_reference")
    );

    let before_withdraw: SessionExportResult = serde_json::from_value(
        client_a
            .call(
                "session.export",
                json!({ "sessionId": sid, "throughSeq": turn1_head }),
            )
            .await
            .expect("prefix before declined withdrawal exports cleanly"),
    )
    .unwrap();
    let exported_json = serde_json::to_string(&before_withdraw.archive).unwrap();
    assert!(!exported_json.contains(&file_id));

    let home_b = IsolatedHome::new("dim-portable-steer-att-dst-");
    let server_b = start_server(
        &home_b,
        CountingModel::new(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_b = WsClient::connect(&server_b).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: Some(sid.clone()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_000),
        events,
    };
    let file_image_source = ImageSource {
        file_id: Some(file_id.clone()),
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        data: None,
        url: None,
    };

    let rejected_archives = [
        mk_archive(vec![
            mk_event(
                "in-1",
                1,
                EventKind::InputMessage(InputMessageData::text("consumed", Some(InputMode::Queue))),
            ),
            mk_event(
                "ic-1",
                2,
                EventKind::InputConsumed(InputConsumedData {
                    input_id: "in-1".into(),
                }),
            ),
            mk_event(
                "sc-1",
                3,
                EventKind::Extension(
                    ExtensionEvent::new(
                        "attachments",
                        "steer-candidate",
                        json!({
                            "withdrawId": "wd-1",
                            "attachments": [{
                                "blockIndex": 0,
                                "fileId": file_id,
                                "name": "replacement.txt",
                                "bytes": 30
                            }]
                        }),
                    )
                    .unwrap(),
                ),
            ),
            mk_event(
                "wd-1",
                4,
                EventKind::InputWithdraw(InputWithdrawData {
                    input_id: "in-1".into(),
                    reason: None,
                    steer: Some(InputMessageData::text(
                        "[replacement.txt]",
                        Some(InputMode::Steer),
                    )),
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "ex-s-1",
                1,
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "c1".into(),
                    task_id: "task-1".into(),
                    description: "bg".into(),
                    title: None,
                    output_path: String::new(),
                    env: None,
                }),
            ),
            mk_event(
                "ex-e-1",
                2,
                EventKind::ExecEnded(ExecEndedData {
                    task_id: "task-1".into(),
                    status: ExecStatus::Completed,
                    result: ToolResult {
                        content: ToolContent::Blocks(vec![ToolContentBlock::Image {
                            source: file_image_source.clone(),
                        }]),
                        structured_content: None,
                        is_error: Some(false),
                        blob_refs: None,
                        background_task: None,
                        context_messages: None,
                        effects: None,
                    },
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "in-1",
                1,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            mk_event(
                "cs-1",
                2,
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    through: 1,
                    trigger: CompactionTrigger::Threshold,
                    strategy: "summary".into(),
                }),
            ),
            mk_event(
                "cr-1",
                3,
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    start: Some(2),
                    through: 1,
                    outcome: ContextCompactionResult::Completed {
                        retain_from: "in-1".into(),
                        replacement: Vec::new(),
                        strategy: "summary".into(),
                        diagnostics: Box::new(CompactionDiagnosticsRecord {
                            reason: CompactionReason::Auto,
                            trigger: CompactionTrigger::Threshold,
                            retain_from: Some("in-1".into()),
                            retain_limit: None,
                            estimated_input_tokens: 100.0,
                            estimated_output_tokens: Some(20.0),
                            entries_replaced: 1,
                            model_call_count: 1,
                            duration_ms: 10,
                            model_usage: None,
                            insufficient_space: None,
                            strategy: CompactionStrategyRecord {
                                kind: "summary".into(),
                                details: Map::new(),
                            },
                        }),
                        context_baseline: vec![ContextBaselineEntry {
                            key: "base-1".into(),
                            source_event: "in-1".into(),
                            message: Arc::new(dim_agent_types::Message {
                                role: Role::User,
                                content: MessageContent::Parts(vec![MessagePart::Image {
                                    source: file_image_source,
                                }]),
                                response_output: None,
                            }),
                        }],
                        replacement_parts: None,
                        pinned_inputs: None,
                        digest_entries: None,
                    },
                }),
            ),
        ]),
    ];

    for bad_archive in rejected_archives {
        let err = client_b
            .call(
                "session.import",
                json!({
                    "cwd": home_b.cwd(),
                    "importKey": "carrier-key",
                    "archive": bad_archive
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["data"]["appError"], json!("unsupported_file_reference"));
    }

    let summaries = client_b.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(summaries.as_array().unwrap().len(), 0);

    let clean_import = client_b
        .call(
            "session.import",
            json!({
                "cwd": home_b.cwd(),
                "importKey": "carrier-key",
                "archive": before_withdraw.archive
            }),
        )
        .await
        .expect("rejected carrier imports must not poison importKey");
    assert!(!clean_import["sessionId"].as_str().unwrap().is_empty());

    server_b.shutdown();
    server_b.join().await.unwrap();
    server_a.shutdown();
    server_a.join().await.unwrap();
}

#[tokio::test]
async fn concurrent_compaction_sequence_round_trips_and_rejects_partial_cut() {
    let home_a = IsolatedHome::new("dim-portable-comp-a-");
    let model_a = CountingModel::new();
    let server_a = start_server(
        &home_a,
        model_a.clone(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_a = WsClient::connect(&server_a).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: Some("Concurrent Compaction".into()),
        source_session_id: Some("src-comp-1".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_000),
        events,
    };

    let full_events = vec![
        mk_event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("hello", Some(InputMode::Queue))),
        ),
        mk_event(
            "ic-1",
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        mk_event(
            "ts-1",
            3,
            EventKind::TurnStart(TurnStartData {
                turn_id: "turn-1".into(),
            }),
        ),
        mk_event(
            "cs-auto",
            4,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: Some("turn-1".into()),
                request_id: Some("req-1".into()),
                command: None,
                through: 3,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        mk_event(
            "cmp-manual",
            5,
            EventKind::ContextCompact(ContextCompactData {}),
        ),
        mk_event(
            "stop-1",
            6,
            EventKind::StopInterrupt(StopInterruptData {
                reason: "user stopped".into(),
                scope: InterruptScope::Turn,
            }),
        ),
        mk_event(
            "cr-manual",
            7,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: Some("turn-1".into()),
                request_id: None,
                command: Some(5),
                start: None,
                through: 6,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
        mk_event(
            "cr-auto",
            8,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: Some("turn-1".into()),
                request_id: Some("req-1".into()),
                command: None,
                start: Some(4),
                through: 3,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
        mk_event(
            "te-1",
            9,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "turn-1".into(),
                outcome: TurnOutcome::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
    ];

    let cut_before_auto_result = mk_archive(full_events[..7].to_vec());
    let cut_err = client_a
        .call(
            "session.import",
            json!({
                "cwd": home_a.cwd(),
                "importKey": "comp-concurrent-key",
                "archive": cut_before_auto_result
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(cut_err["code"], json!(-32602));
    assert_eq!(
        client_a
            .call("session.summaries", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let imported_a: SessionImportResult = serde_json::from_value(
        client_a
            .call(
                "session.import",
                json!({
                    "cwd": home_a.cwd(),
                    "importKey": "comp-concurrent-key",
                    "archive": mk_archive(full_events.clone())
                }),
            )
            .await
            .expect("full concurrent compaction trace imports cleanly"),
    )
    .unwrap();
    assert_eq!(imported_a.sequence, 10);

    client_a
        .call(
            "session.attach",
            json!({ "sessionId": imported_a.session_id }),
        )
        .await
        .expect("attach imported concurrent compaction session");
    let after_attach = read_stored_main_events(&server_a, &imported_a.session_id).await;
    let appended_on_attach: Vec<&str> = after_attach[10..]
        .iter()
        .map(|event| event.kind.key())
        .collect();
    assert!(
        !appended_on_attach.iter().any(|kind| matches!(
            *kind,
            "context/compaction"
                | "turn/end"
                | "approval/cancelled"
                | "step/tool-result"
                | "step/model-output-end"
                | "exec/ended"
                | "input/deleted"
        )),
        "opening concurrent compaction archive must append zero historical settlement events: {appended_on_attach:?}"
    );
    assert_eq!(model_a.count(), 0);

    let export_cut_err = client_a
        .call(
            "session.export",
            json!({ "sessionId": imported_a.session_id, "throughSeq": 7 }),
        )
        .await
        .unwrap_err();
    assert_eq!(export_cut_err["code"], json!(-32602));

    let reexported: SessionExportResult = serde_json::from_value(
        client_a
            .call(
                "session.export",
                json!({ "sessionId": imported_a.session_id }),
            )
            .await
            .expect("re-export settled concurrent compaction session"),
    )
    .unwrap();
    assert_eq!(&reexported.archive.events[..9], &full_events[..]);

    let home_b = IsolatedHome::new("dim-portable-comp-b-");
    let model_b = CountingModel::new();
    let server_b = start_server(
        &home_b,
        model_b.clone(),
        CountingRiskyTools::new(),
        PermissionPolicy::default(),
    )
    .await;
    let mut client_b = WsClient::connect(&server_b).await;

    let imported_b: SessionImportResult = serde_json::from_value(
        client_b
            .call(
                "session.import",
                json!({
                    "cwd": home_b.cwd(),
                    "archive": reexported.archive
                }),
            )
            .await
            .expect("round-trip import of concurrent compaction archive"),
    )
    .unwrap();
    client_b
        .call(
            "session.attach",
            json!({ "sessionId": imported_b.session_id }),
        )
        .await
        .expect("attach round-tripped session");
    client_b
        .call(
            "session.submit",
            json!({
                "sessionId": imported_b.session_id,
                "branchId": "main",
                "text": "follow-up after concurrent compaction"
            }),
        )
        .await
        .expect("submit follow-up turn");
    client_b
        .call(
            "session.idle",
            json!({ "sessionId": imported_b.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert_eq!(model_b.count(), 1);

    server_b.shutdown();
    server_b.join().await.unwrap();
    server_a.shutdown();
    server_a.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archived_exec_output_stays_isolated_from_destination_ownership() {
    let home = IsolatedHome::new("dim-portable-exec-own-");
    let output_root = home.root_path().join("outputs");
    std::fs::create_dir_all(&output_root).unwrap();
    let secret_file = home.root_path().join("destination-secret.txt");
    std::fs::write(&secret_file, "TOP_SECRET_DESTINATION_DATA").unwrap();
    let secret_path = secret_file.to_string_lossy().into_owned();

    let model = CountingModel::new();
    let server = start_server_with_local_exec(
        &home,
        model.clone(),
        PermissionPolicy::default(),
        output_root.clone(),
    )
    .await;
    let mut client = LocalClient::connect(&server).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: Some("foreign-session".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_000),
        events,
    };

    let foreign_exec_path = mk_archive(vec![
        mk_event(
            "ex-s-foreign",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "stolen-task".into(),
                description: "foreign exec".into(),
                title: None,
                output_path: secret_path.clone(),
                env: None,
            }),
        ),
        mk_event(
            "ex-e-foreign",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "stolen-task".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
    ]);
    let foreign_bg_info = mk_archive(vec![
        mk_event(
            "tc-1",
            1,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "exec".into(),
                    input: Map::new(),
                }],
            }),
        ),
        mk_event(
            "tr-1",
            2,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-1".into()),
                results: vec![ToolCallResult {
                    call_id: "c1".into(),
                    result: ToolResult {
                        content: ToolContent::Text("started".into()),
                        structured_content: None,
                        is_error: Some(false),
                        blob_refs: None,
                        background_task: Some(BackgroundTaskInfo {
                            task_id: "stolen-task".into(),
                            wake_policy: WakePolicy::Auto,
                            output_path: Some(secret_path),
                            description: Some("foreign exec".into()),
                        }),
                        context_messages: None,
                        effects: None,
                    },
                }],
            }),
        ),
    ]);

    for bad_archive in [foreign_exec_path, foreign_bg_info] {
        let err = client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "exec-ownership-key",
                    "archive": bad_archive
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["data"]["appError"], json!("unsupported_file_reference"));
    }
    assert_eq!(
        client
            .call("session.summaries", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let pathless_control = mk_archive(vec![
        mk_event(
            "ex-s-archived",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "archived-task".into(),
                description: "archived bg".into(),
                title: None,
                output_path: String::new(),
                env: None,
            }),
        ),
        mk_event(
            "ex-e-archived",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "archived-task".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
    ]);
    let imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "exec-ownership-key",
                    "archive": pathless_control
                }),
            )
            .await
            .expect("pathless cancelled control imports cleanly"),
    )
    .unwrap();
    let pre_local_seq = imported.sequence;

    client
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach imported session");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle");
    assert_eq!(model.count(), 0);

    let archived_page_err = client
        .call(
            "session.exec.output.page",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "taskId": "archived-task",
                "cursor": 0,
                "limit": 1024
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        archived_page_err["data"]["appError"],
        json!("exec_task_unknown")
    );

    let local_output_file = output_root
        .join(&imported.session_id)
        .join("local-task.log");
    std::fs::create_dir_all(local_output_file.parent().unwrap()).unwrap();
    std::fs::write(&local_output_file, "DESTINATION_OWNED_OUTPUT\n").unwrap();
    let local_output_path = local_output_file.to_string_lossy().into_owned();

    let session = server
        .agent()
        .unwrap()
        .get_session(&imported.session_id)
        .expect("loaded imported session");
    let main_line = session.line("main").expect("main line");
    let ended = main_line
        .timeline()
        .append_batch(vec![
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t-dest".into(),
                request_id: "r-dest".into(),
                call_id: "c-dest".into(),
                task_id: "local-task".into(),
                description: "destination task".into(),
                title: None,
                output_path: local_output_path,
                env: None,
            })
            .into(),
            EventKind::ExecEnded(ExecEndedData {
                task_id: "local-task".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            })
            .into(),
        ])
        .expect("append destination-owned exec events");
    main_line
        .timeline()
        .published(ended.last().unwrap().sequence)
        .await
        .expect("destination exec published");

    let local_page = client
        .call(
            "session.exec.output.page",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "taskId": "local-task",
                "cursor": 0,
                "limit": 1024
            }),
        )
        .await
        .expect("ordinary destination-owned output remains readable");
    assert_eq!(local_page["text"], json!("DESTINATION_OWNED_OUTPUT\n"));

    let export_err = client
        .call(
            "session.export",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        export_err["data"]["appError"],
        json!("unsupported_file_reference")
    );

    let prefix_export: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({
                    "sessionId": imported.session_id,
                    "throughSeq": pre_local_seq
                }),
            )
            .await
            .expect("prefix before destination-local output path exports cleanly"),
    )
    .unwrap();
    assert_eq!(prefix_export.archive.cut_seq, Some(pre_local_seq));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_point_alignment_prevents_recovery_turns_and_settlement_on_attach() {
    let home = IsolatedHome::new("dim-portable-recovery-align-");
    let output_root = home.root_path().join("outputs");
    std::fs::create_dir_all(&output_root).unwrap();

    let model = CountingModel::new();
    let server = start_server_with_local_exec(
        &home,
        model.clone(),
        PermissionPolicy::default(),
        output_root,
    )
    .await;
    let mut client = LocalClient::connect(&server).await;

    let mk_event = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: Some("src-align".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_000),
        events,
    };
    let req = || {
        Arc::new(ModelRequest {
            provider_id: "mock".into(),
            model_id: "m1".into(),
            capability_snapshot: None,
            messages: vec![],
            tools: None,
            system: None,
            config: None,
            metadata: None,
        })
    };

    let unsafe_archives = [
        mk_archive(vec![
            mk_event(
                "ex-s-1",
                1,
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "c1".into(),
                    task_id: "task-unwoken".into(),
                    description: "bg".into(),
                    title: None,
                    output_path: String::new(),
                    env: None,
                }),
            ),
            mk_event(
                "ex-e-1",
                2,
                EventKind::ExecEnded(ExecEndedData {
                    task_id: "task-unwoken".into(),
                    status: ExecStatus::Completed,
                    result: ToolResult::text("done"),
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "in-append",
                1,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            mk_event(
                "ia-queued",
                2,
                EventKind::InputApplied(InputAppliedData {
                    input_id: "in-append".into(),
                    mode: Some(InputMode::Queue),
                }),
            ),
        ]),
        mk_archive(vec![
            mk_event(
                "in-append-default",
                1,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            mk_event(
                "ia-default",
                2,
                EventKind::InputApplied(InputAppliedData {
                    input_id: "in-append-default".into(),
                    mode: None,
                }),
            ),
        ]),
        mk_archive(vec![mk_event(
            "prep-open",
            1,
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                through: 1,
                request: req(),
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            }),
        )]),
        mk_archive(vec![
            mk_event(
                "prep-open",
                1,
                EventKind::ContextPrepare(ContextPrepareData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    through: 1,
                    request: req(),
                    configuration: None,
                    prompt: None,
                    recovery: None,
                    failure_chain: None,
                }),
            ),
            mk_event(
                "mc-open",
                2,
                EventKind::ModelCall(ModelCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    request: req(),
                    configuration: None,
                    prompt: None,
                    failure_chain: None,
                }),
            ),
        ]),
    ];

    for bad_archive in unsafe_archives {
        let err = client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "align-reuse-key",
                    "archive": bad_archive
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["code"], json!(-32602));
    }
    assert_eq!(
        client
            .call("session.summaries", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let mut wake_msg = mk_event(
        "wake-1",
        5,
        EventKind::InputMessage(InputMessageData {
            blocks: vec![InputBlock::Raw {
                text: "wake".into(),
                key: None,
                retire: false,
            }],
            mode: Some(InputMode::Steer),
            ..Default::default()
        }),
    );
    wake_msg.tags = Some(vec![
        "exec-wake-task:task-completed".into(),
        "exec-wake-result:ex-e-completed".into(),
    ]);

    let passive_combined_archive = mk_archive(vec![
        mk_event(
            "ex-s-cancelled",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t0".into(),
                request_id: "r0".into(),
                call_id: "c0".into(),
                task_id: "task-cancelled".into(),
                description: "cancelled bg".into(),
                title: None,
                output_path: String::new(),
                env: None,
            }),
        ),
        mk_event(
            "ex-e-cancelled",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-cancelled".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
        mk_event(
            "ex-s-completed",
            3,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "task-completed".into(),
                description: "completed bg".into(),
                title: None,
                output_path: String::new(),
                env: None,
            }),
        ),
        mk_event(
            "ex-e-completed",
            4,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-completed".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("done"),
            }),
        ),
        wake_msg,
        mk_event(
            "ic-wake",
            6,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "wake-1".into(),
            }),
        ),
        mk_event(
            "in-append",
            7,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        mk_event(
            "ia-append",
            8,
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-append".into(),
                mode: Some(InputMode::Append),
            }),
        ),
        mk_event(
            "ts-1",
            9,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t2".into(),
            }),
        ),
        mk_event(
            "prep-1",
            10,
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                through: 9,
                request: req(),
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            }),
        ),
        mk_event(
            "mc-1",
            11,
            EventKind::ModelCall(ModelCallData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                request: req(),
                configuration: None,
                prompt: None,
                failure_chain: None,
            }),
        ),
        mk_event(
            "moe-1",
            12,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        ),
        mk_event(
            "te-1",
            13,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t2".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
    ]);

    let imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "align-reuse-key",
                    "archive": passive_combined_archive
                }),
            )
            .await
            .expect("passive controls import cleanly with reused key"),
    )
    .unwrap();
    assert_eq!(imported.sequence, 14);

    client
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach passive controls session");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle after attach");
    assert_eq!(model.count(), 0);

    let after_attach = read_stored_main_events(&server, &imported.session_id).await;
    let appended_on_attach = &after_attach[14..];
    for event in appended_on_attach {
        let kind = event.kind.key();
        assert!(
            !matches!(
                kind,
                "turn/start"
                    | "turn/end"
                    | "step/model-output-end"
                    | "step/tool-result"
                    | "context/compaction"
                    | "exec/ended"
                    | "input/deleted"
                    | "approval/cancelled"
            ),
            "passive controls must open with zero historical settlement: {event:?}"
        );
        assert!(
            !event.tags.iter().flatten().any(|tag| {
                tag.starts_with("exec-wake-result:") || tag.starts_with("exec-wake-task:")
            }),
            "passive controls must not repost any background task wake: {event:?}"
        );
        if let EventKind::InputMessage(data) = &event.kind {
            assert_eq!(
                data.effective_mode(),
                InputMode::Append,
                "opening must not append driving input/message: {event:?}"
            );
        }
        if let EventKind::InputApplied(data) = &event.kind {
            assert_eq!(
                data.mode.unwrap_or_default(),
                InputMode::Append,
                "opening must not append driving input/applied: {event:?}"
            );
        }
    }

    for unsafe_cut in [4u64, 10, 11] {
        let cut_err = client
            .call(
                "session.export",
                json!({
                    "sessionId": imported.session_id,
                    "throughSeq": unsafe_cut
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(cut_err["code"], json!(-32602));
    }

    let safe_cut: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({
                    "sessionId": imported.session_id,
                    "throughSeq": 2
                }),
            )
            .await
            .expect("export cut after cancelled exec succeeds"),
    )
    .unwrap();
    assert_eq!(safe_cut.archive.cut_seq, Some(2));

    let full_export: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({ "sessionId": imported.session_id }),
            )
            .await
            .expect("full export of passive controls succeeds"),
    )
    .unwrap();
    assert!(full_export.archive.events.len() >= 14);

    client
        .call(
            "session.submit",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "text": "follow-up turn works cleanly"
            }),
        )
        .await
        .expect("submit follow-up turn");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert_eq!(model.count(), 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_aligned_admission_and_nested_tool_history_flow() {
    let home = IsolatedHome::new("dim-portable-scope-");
    let output_root = home.root_path().join("outputs");
    std::fs::create_dir_all(&output_root).unwrap();

    let model = CountingModel::new();
    let server = start_server_with_local_exec(
        &home,
        model.clone(),
        PermissionPolicy::default(),
        output_root,
    )
    .await;
    let mut client = LocalClient::connect(&server).await;

    let scoped = |id: &str, sequence: u64, parent: Option<&str>, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: parent.map(str::to_owned),
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: Some("src-scope".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_000),
        events,
    };

    let unsafe_scoped_archives = [
        mk_archive(vec![
            scoped(
                "in-append",
                1,
                None,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            scoped(
                "ia-queued-parent",
                2,
                Some("outer-1"),
                EventKind::InputApplied(InputAppliedData {
                    input_id: "in-append".into(),
                    mode: Some(InputMode::Queue),
                }),
            ),
        ]),
        mk_archive(vec![
            scoped(
                "in-append-default",
                1,
                None,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            scoped(
                "ia-default-parent",
                2,
                Some("outer-1"),
                EventKind::InputApplied(InputAppliedData {
                    input_id: "in-append-default".into(),
                    mode: None,
                }),
            ),
        ]),
        mk_archive(vec![
            scoped(
                "in-withdraw-target",
                1,
                None,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            scoped(
                "wd-parent",
                2,
                Some("outer-1"),
                EventKind::InputWithdraw(InputWithdrawData {
                    input_id: "in-withdraw-target".into(),
                    reason: Some("cancel".into()),
                    steer: None,
                }),
            ),
        ]),
        mk_archive(vec![scoped(
            "ts-parent-only",
            1,
            Some("outer-1"),
            EventKind::TurnStart(TurnStartData {
                turn_id: "t-parent".into(),
            }),
        )]),
    ];

    for bad_archive in unsafe_scoped_archives {
        let err = client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "scope-reuse-key",
                    "archive": bad_archive
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["code"], json!(-32602));
    }
    assert_eq!(
        client
            .call("session.summaries", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let valid_nested_archive = mk_archive(vec![
        scoped(
            "in-append",
            1,
            None,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        scoped(
            "ia-append-parent",
            2,
            Some("outer-1"),
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-append".into(),
                mode: Some(InputMode::Append),
            }),
        ),
        scoped(
            "in-user",
            3,
            None,
            EventKind::InputMessage(InputMessageData::text(
                "run nested check",
                Some(InputMode::Queue),
            )),
        ),
        scoped(
            "ia-user",
            4,
            None,
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-user".into(),
                mode: Some(InputMode::Queue),
            }),
        ),
        scoped(
            "ic-user",
            5,
            None,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-user".into(),
            }),
        ),
        scoped(
            "ts-1",
            6,
            None,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t1".into(),
            }),
        ),
        scoped(
            "ms-1",
            7,
            None,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
            }),
        ),
        scoped(
            "tus-1",
            8,
            None,
            EventKind::ToolUseStart(ToolUseStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "outer-1".into(),
                name: "codemode".into(),
            }),
        ),
        scoped(
            "tu-1",
            9,
            None,
            EventKind::ToolUse(ToolUseData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call: ToolCall {
                    id: "outer-1".into(),
                    name: "codemode".into(),
                    input: Map::new(),
                },
            }),
        ),
        scoped(
            "moe-1",
            10,
            None,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            }),
        ),
        scoped(
            "tc-outer",
            11,
            None,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "outer-1".into(),
                    name: "codemode".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tstart-outer",
            12,
            None,
            EventKind::ToolStart(ToolStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-outer".into(),
                call_id: "outer-1".into(),
            }),
        ),
        scoped(
            "tc-inner",
            13,
            Some("outer-1"),
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "inner-1".into(),
                    name: "read".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tstart-inner",
            14,
            Some("outer-1"),
            EventKind::ToolStart(ToolStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-inner".into(),
                call_id: "inner-1".into(),
            }),
        ),
        scoped(
            "ap-req-inner",
            15,
            Some("outer-1"),
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "ap-inner-1".into(),
                source: BranchSource::Tool {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "inner-1".into(),
                },
                call: ApprovalCallData {
                    name: "read".into(),
                    input: Map::new(),
                },
                reason: "confirm".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        ),
        scoped(
            "ap-res-inner",
            16,
            Some("outer-1"),
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "ap-inner-1".into(),
                decision: ApprovalDecision::Allow,
                reason: None,
            }),
        ),
        scoped(
            "tcomp-inner",
            17,
            Some("outer-1"),
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-inner".into(),
                call_id: "inner-1".into(),
                result: ToolResult::text("inner ok"),
            }),
        ),
        scoped(
            "tr-inner",
            18,
            Some("outer-1"),
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-inner".into()),
                results: vec![ToolCallResult {
                    call_id: "inner-1".into(),
                    result: ToolResult::text("inner ok"),
                }],
            }),
        ),
        scoped(
            "tcomp-outer",
            19,
            None,
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-outer".into(),
                call_id: "outer-1".into(),
                result: ToolResult::text("outer ok"),
            }),
        ),
        scoped(
            "tr-outer",
            20,
            None,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-outer".into()),
                results: vec![ToolCallResult {
                    call_id: "outer-1".into(),
                    result: ToolResult::text("outer ok"),
                }],
            }),
        ),
        scoped(
            "ms-2",
            21,
            None,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t1".into(),
                request_id: "r2".into(),
            }),
        ),
        scoped(
            "txt-2",
            22,
            None,
            EventKind::Text(TextData {
                turn_id: "t1".into(),
                request_id: "r2".into(),
                delta: "nested completed".into(),
            }),
        ),
        scoped(
            "moe-2",
            23,
            None,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r2".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        ),
        scoped(
            "te-1",
            24,
            None,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t1".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
    ]);

    let imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "scope-reuse-key",
                    "archive": valid_nested_archive
                }),
            )
            .await
            .expect("nested tool history imports cleanly with reused key"),
    )
    .unwrap();
    assert_eq!(imported.sequence, 25);

    client
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach nested tool session");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle after attach");
    assert_eq!(model.count(), 0);

    let after_attach = read_stored_main_events(&server, &imported.session_id).await;
    for event in &after_attach[25..] {
        let kind = event.kind.key();
        assert!(
            !matches!(
                kind,
                "turn/start"
                    | "turn/end"
                    | "step/model-output-end"
                    | "step/tool-result"
                    | "context/compaction"
                    | "exec/ended"
                    | "input/deleted"
                    | "approval/cancelled"
            ),
            "nested tool history must open without historical settlement: {event:?}"
        );
    }

    for unsafe_cut in [15u64, 17, 20] {
        let cut_err = client
            .call(
                "session.export",
                json!({
                    "sessionId": imported.session_id,
                    "throughSeq": unsafe_cut
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(cut_err["code"], json!(-32602));
    }

    let exported: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({ "sessionId": imported.session_id }),
            )
            .await
            .expect("nested tool history exports cleanly"),
    )
    .unwrap();
    assert!(
        exported
            .archive
            .events
            .iter()
            .any(|event| event.parent_call_id.as_deref() == Some("outer-1"))
    );

    client
        .call(
            "session.submit",
            json!({
                "sessionId": imported.session_id,
                "branchId": "main",
                "text": "follow-up after nested tool history"
            }),
        )
        .await
        .expect("submit follow-up");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle follow-up");
    assert_eq!(model.count(), 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settled_respond_then_cancelled_and_accepted_denial_round_trip_without_replay() {
    let home = IsolatedHome::new("dim-portable-approval-rt-");
    let output_root = home.root_path().join("outputs");
    std::fs::create_dir_all(&output_root).unwrap();

    let model = CountingModel::new();
    let server = start_server_with_local_exec(
        &home,
        model.clone(),
        PermissionPolicy::default(),
        output_root,
    )
    .await;
    let mut client = LocalClient::connect(&server).await;

    let ev = |id: &str, sequence: u64, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    };
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: PORTABLE_ARCHIVE_VERSION,
        title: Some("Approval round-trip".into()),
        source_session_id: Some("src-approval-rt".into()),
        source_branch_id: Some("main".into()),
        cut_seq: Some(events.len() as u64),
        exported_at_ms: Some(1_700_000_000_999),
        events,
    };

    // Unstripped settled history: Turn 1 stop-before-denial (committed rejected respond followed
    // by approval/cancelled) + Turn 2 accepted denial with bounded reason.
    let settled_events = vec![
        ev(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("run tool 1", Some(InputMode::Queue))),
        ),
        ev(
            "ia-1",
            2,
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-1".into(),
                mode: Some(InputMode::Queue),
            }),
        ),
        ev(
            "ic-1",
            3,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        ev(
            "ts-1",
            4,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t1".into(),
            }),
        ),
        ev(
            "ms-1",
            5,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
            }),
        ),
        ev(
            "tus-1",
            6,
            EventKind::ToolUseStart(ToolUseStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                name: "confirm".into(),
            }),
        ),
        ev(
            "tu-1",
            7,
            EventKind::ToolUse(ToolUseData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call: ToolCall {
                    id: "c1".into(),
                    name: "confirm".into(),
                    input: Map::new(),
                },
            }),
        ),
        ev(
            "moe-1",
            8,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            }),
        ),
        ev(
            "tc-1",
            9,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "confirm".into(),
                    input: Map::new(),
                }],
            }),
        ),
        ev(
            "ap-req-1",
            10,
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "ap-stopped".into(),
                source: BranchSource::Tool {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "c1".into(),
                },
                call: ApprovalCallData {
                    name: "confirm".into(),
                    input: Map::new(),
                },
                reason: "confirm".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        ),
        ev(
            "stop-1",
            11,
            EventKind::StopInterrupt(StopInterruptData {
                reason: "user stop".into(),
                scope: InterruptScope::Turn,
            }),
        ),
        ev(
            "ap-res-1",
            12,
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "ap-stopped".into(),
                decision: ApprovalDecision::Deny,
                reason: Some("rejected after stop".into()),
            }),
        ),
        ev(
            "ap-can-1",
            13,
            EventKind::ApprovalCancelled(ApprovalCancelledData {
                approval_id: "ap-stopped".into(),
                reason: "Tool execution cancelled".into(),
            }),
        ),
        ev(
            "tr-1",
            14,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-1".into()),
                results: vec![ToolCallResult {
                    call_id: "c1".into(),
                    result: ToolResult::error("Tool execution cancelled"),
                }],
            }),
        ),
        ev(
            "te-1",
            15,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t1".into(),
                outcome: TurnOutcome::Cancelled {
                    reason: "user stop".into(),
                },
            }),
        ),
        ev(
            "in-2",
            16,
            EventKind::InputMessage(InputMessageData::text("run tool 2", Some(InputMode::Queue))),
        ),
        ev(
            "ia-2",
            17,
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-2".into(),
                mode: Some(InputMode::Queue),
            }),
        ),
        ev(
            "ic-2",
            18,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-2".into(),
            }),
        ),
        ev(
            "ts-2",
            19,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t2".into(),
            }),
        ),
        ev(
            "ms-2",
            20,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
            }),
        ),
        ev(
            "tus-2",
            21,
            EventKind::ToolUseStart(ToolUseStartData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                call_id: "c2".into(),
                name: "confirm".into(),
            }),
        ),
        ev(
            "tu-2",
            22,
            EventKind::ToolUse(ToolUseData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                call: ToolCall {
                    id: "c2".into(),
                    name: "confirm".into(),
                    input: Map::new(),
                },
            }),
        ),
        ev(
            "moe-2",
            23,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            }),
        ),
        ev(
            "tc-2",
            24,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                calls: vec![ToolCall {
                    id: "c2".into(),
                    name: "confirm".into(),
                    input: Map::new(),
                }],
            }),
        ),
        ev(
            "ap-req-2",
            25,
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "ap-accepted".into(),
                source: BranchSource::Tool {
                    turn_id: "t2".into(),
                    request_id: "r2".into(),
                    call_id: "c2".into(),
                },
                call: ApprovalCallData {
                    name: "confirm".into(),
                    input: Map::new(),
                },
                reason: "confirm".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        ),
        ev(
            "ap-res-2",
            26,
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "ap-accepted".into(),
                decision: ApprovalDecision::Deny,
                reason: Some("accepted reason".into()),
            }),
        ),
        ev(
            "tr-2",
            27,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t2".into(),
                request_id: "r2".into(),
                call_event_id: Some("tc-2".into()),
                results: vec![ToolCallResult {
                    call_id: "c2".into(),
                    result: ToolResult::error("Tool execution denied by user: accepted reason"),
                }],
            }),
        ),
        ev(
            "ms-3",
            28,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t2".into(),
                request_id: "r3".into(),
            }),
        ),
        ev(
            "txt-3",
            29,
            EventKind::Text(TextData {
                turn_id: "t2".into(),
                request_id: "r3".into(),
                delta: "understood".into(),
            }),
        ),
        ev(
            "moe-3",
            30,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t2".into(),
                request_id: "r3".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        ),
        ev(
            "te-2",
            31,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t2".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
    ];

    // 1. Unresolved cuts (after approval/request or after stop+respond before settlement) fail
    //    before publishing any Session or reserving importKey.
    for cut_len in [10usize, 12] {
        let err = client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "approval-roundtrip-key",
                    "archive": mk_archive(settled_events[..cut_len].to_vec()),
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(err["code"], json!(-32602));
    }
    assert_eq!(
        client
            .call("session.summaries", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // 2. Direct import of unstripped settled response-then-cancellation archive succeeds (reusing
    //    importKey), opens silently with zero replay, omits rejected feedback in recall, and
    //    preserves the accepted denial reason.
    let imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "importKey": "approval-roundtrip-key",
                    "archive": mk_archive(settled_events),
                }),
            )
            .await
            .expect("settled respond-then-cancel archive imports cleanly"),
    )
    .unwrap();
    client
        .call(
            "session.attach",
            json!({ "sessionId": imported.session_id }),
        )
        .await
        .expect("attach imported");
    client
        .call(
            "session.idle",
            json!({ "sessionId": imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle after attach");
    assert_eq!(model.count(), 0);

    let stored = read_stored_main_events(&server, &imported.session_id).await;
    for event in &stored[32..] {
        let kind = event.kind.key();
        assert!(
            !matches!(
                kind,
                "turn/start"
                    | "turn/end"
                    | "step/tool-result"
                    | "approval/cancelled"
                    | "input/deleted"
            ),
            "settled approval import must not trigger recovery writes: {event:?}"
        );
    }
    let stored_arc: Vec<Arc<AgentEvent>> = stored.iter().cloned().map(Arc::new).collect();
    let recall_t1 = serde_json::from_value(json!({ "open": "ts-1" })).unwrap();
    let ToolContent::Text(t1_text) =
        dim_agent_capabilities::narrative::testing::Narrative::new(&stored_arc)
            .answer("later-turn", &recall_t1)
            .content
    else {
        panic!("expected recall text for turn 1");
    };
    assert!(
        !t1_text.contains("rejected after stop"),
        "turn 1 recall must not attribute rejected feedback: {t1_text}"
    );
    let recall_t2 = serde_json::from_value(json!({ "open": "ts-2" })).unwrap();
    let ToolContent::Text(t2_text) =
        dim_agent_capabilities::narrative::testing::Narrative::new(&stored_arc)
            .answer("later-turn", &recall_t2)
            .content
    else {
        panic!("expected recall text for turn 2");
    };
    assert!(
        t2_text.contains("denied by the user: \"accepted reason\""),
        "turn 2 recall must preserve accepted denial reason: {t2_text}"
    );

    // 3. Re-exporting the imported session strips the superseded rejected approval/respond while
    //    preserving cancellation and the accepted denial reason, and re-imports cleanly.
    let re_exported: SessionExportResult = serde_json::from_value(
        client
            .call(
                "session.export",
                json!({ "sessionId": imported.session_id }),
            )
            .await
            .expect("re-export settled approval session"),
    )
    .unwrap();
    let re_exported_json = serde_json::to_string(&re_exported.archive).unwrap();
    assert!(
        !re_exported_json.contains("rejected after stop"),
        "re-export must strip superseded rejected feedback: {re_exported_json}"
    );
    assert!(
        re_exported_json.contains("accepted reason"),
        "re-export must keep accepted denial reason: {re_exported_json}"
    );

    let re_imported: SessionImportResult = serde_json::from_value(
        client
            .call(
                "session.import",
                json!({
                    "cwd": home.cwd(),
                    "archive": re_exported.archive,
                }),
            )
            .await
            .expect("re-import stripped archive"),
    )
    .unwrap();
    client
        .call(
            "session.attach",
            json!({ "sessionId": re_imported.session_id }),
        )
        .await
        .expect("attach re-imported");
    client
        .call(
            "session.idle",
            json!({ "sessionId": re_imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("idle re-imported");
    assert_eq!(model.count(), 0);

    let re_stored = read_stored_main_events(&server, &re_imported.session_id).await;
    let re_stored_arc: Vec<Arc<AgentEvent>> = re_stored.iter().cloned().map(Arc::new).collect();
    let ToolContent::Text(re_t1_text) =
        dim_agent_capabilities::narrative::testing::Narrative::new(&re_stored_arc)
            .answer("later-turn", &recall_t1)
            .content
    else {
        panic!("expected recall text for re-imported turn 1");
    };
    assert!(!re_t1_text.contains("rejected after stop"));
    let ToolContent::Text(re_t2_text) =
        dim_agent_capabilities::narrative::testing::Narrative::new(&re_stored_arc)
            .answer("later-turn", &recall_t2)
            .content
    else {
        panic!("expected recall text for re-imported turn 2");
    };
    assert!(re_t2_text.contains("denied by the user: \"accepted reason\""));

    client
        .call(
            "session.submit",
            json!({
                "sessionId": re_imported.session_id,
                "branchId": "main",
                "text": "continue after approval round-trip"
            }),
        )
        .await
        .expect("follow-up submit");
    client
        .call(
            "session.idle",
            json!({ "sessionId": re_imported.session_id, "branchId": "main" }),
        )
        .await
        .expect("follow-up idle");
    assert_eq!(model.count(), 1);

    server.shutdown();
    server.join().await.unwrap();
}
