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
        PORTABLE_ARCHIVE_VERSION, PortableSessionArchive, SessionExport, SessionExportResult,
        SessionImport, SessionImportResult,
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
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("isolated temp home");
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
}

async fn start_server(
    home: &IsolatedHome,
    model: Arc<CountingModel>,
    tools: Arc<CountingRiskyTools>,
    permission_policy: PermissionPolicy,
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
    serve(builder_with_counters(model, tools), config)
        .await
        .expect("start app server")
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
        }, // WorkspaceWrite + interactive -> asks approval for execute_process risky_op!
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

    // Turn 1: user prompt triggers tool call + approval request -> allow -> tool result -> assistant reply.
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

    // Turn 2: plain conversational follow-up.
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

    // Export full history via RPC.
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

    // Requesting a future throughSeq beyond published head is rejected cleanly.
    let future_err = client_a
        .call(
            "session.export",
            json!({ "sessionId": source_sid, "throughSeq": full_head + 5 }),
        )
        .await
        .unwrap_err();
    assert_eq!(future_err["code"], json!(-32602));

    // Library helper produces matching events (ignoring exportedAtMs clock).
    let helper_export = server_a
        .export_session(SessionExport {
            session_id: source_sid.clone(),
            branch_id: None,
            through_seq: None,
        })
        .await
        .expect("library export helper");
    assert_eq!(helper_export.archive.events, exported_full.archive.events);

    // Export truncated prefix at Turn 1 boundary.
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

    // Spin up a completely fresh isolated home B with fresh counters.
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

    // Import full archive over RPC.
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

    // Zero model calls and zero tool executions during import, and session is NOT loaded yet!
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

    // Verify stored history matches archive events verbatim + provenance event at N + 1.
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

    // Attach to imported session -> still zero model/tool execution (no auto-turn, no replay).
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

    // Submit follow-up Turn 3 on the imported session -> must run cleanly with full imported context
    // and ZERO replay of Turn 1's historical tool call!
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

    // Import truncated archive via library helper and verify Turn 2 is absent and follow-up works.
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

    // Create a child branch and run a turn on it.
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

    // Shut down server_1 cleanly so the database holds the session on disk, completely unloaded.
    drop(client_1);
    server_1.shutdown();
    server_1.join().await.unwrap();

    // Start server_2 on the SAME isolated home: session `sid` is persisted on disk and NOT loaded.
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

    // Export default branch (main) while idle/unloaded.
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

    // Export explicit child branch while idle/unloaded.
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

    // Crucial invariant: neither export loaded or pinned the idle session, and zero tools/models ran.
    assert!(
        server_2.agent().unwrap().get_session(&sid).is_none(),
        "session.export must never load or pin an idle Session"
    );
    assert_eq!(model_2.count(), 0);
    assert_eq!(tools_2.count(), 0);

    // Import the flattened child branch archive into a fresh home and continue cleanly!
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

    // 1. Bad formatVersion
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

    // 2. Non-contiguous sequences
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

    // 3. Oversized event (> 8 MiB, still under 16 MiB RPC frame limit)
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

    // 4. Unknown fields in PortableSessionArchive & params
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

    // 5. Unpaired tool result & unfinished tool call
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

    // 6. Forbidden PermissionChanged inside archive -> permission_escalation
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

    // 7. Forbidden host-config extension inside archive -> permission_escalation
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

    // 8. Widening permissionPolicy param (FullAccess or dropping host disallowed_tools) -> permission_escalation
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

    // Verify ZERO sessions were created by any rejected import.
    let summaries = client.call("session.summaries", json!({})).await.unwrap();
    assert_eq!(summaries.as_array().unwrap().len(), 0);

    // 9. Narrowing permissionPolicy (keeps host bound + adds extra denial) succeeds.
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

    // Specifying both importKey and launchKey is rejected.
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

    // Invalid request with an importKey must NOT poison the key for a later valid import.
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

    // First valid import with importKey.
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

    // Retry with identical payload returns the exact same Session without creating a duplicate or loading it.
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

    // Retry with same key but different content fails with session_launch_conflict.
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

    // launchKey alias works identically and returns session_closed after deletion.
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

    // Deleting the imported session causes retries of its key to return session_closed (no resurrection).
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

    server.shutdown();
    server.join().await.unwrap();
}
