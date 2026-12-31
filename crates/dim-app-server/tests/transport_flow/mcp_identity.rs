use super::deletion::Store;
use super::*;
use dim_agent_runtime::Session;
use serde_json::Map;

struct CaptureTimeline {
    slot: Arc<std::sync::Mutex<Option<Arc<dim_agent_runtime::Timeline>>>>,
    timeline: rutis::host::Key<dim_agent_runtime::Timeline>,
}
impl CaptureTimeline {
    fn new(
        names: &dim_agent_runtime::Names<'_>,
        slot: Arc<std::sync::Mutex<Option<Arc<dim_agent_runtime::Timeline>>>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            slot,
            timeline: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for CaptureTimeline {
    fn name(&self) -> &str {
        "mcp-identity-timeline"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.timeline.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            *self.slot.lock().unwrap() = Some(timeline);
            Ok(rutis::host::Effect::Done)
        })
    }
}

type ProgressCells = Arc<
    std::sync::Mutex<
        std::collections::HashMap<
            String,
            Arc<dim_agent_capabilities::model_provider::ModelProvider>,
        >,
    >,
>;

struct CaptureProgress {
    cells: ProgressCells,
    provider: rutis::host::Key<dim_agent_capabilities::model_provider::ModelProvider>,
    identity: rutis::host::Key<dim_agent_runtime::SessionScope>,
}
impl CaptureProgress {
    fn new(names: &dim_agent_runtime::Names<'_>, cells: ProgressCells) -> rutis::Result<Self> {
        Ok(Self {
            cells,
            provider: names.key()?,
            identity: names.key()?,
        })
    }
}
impl rutis::host::DynPlugin for CaptureProgress {
    fn name(&self) -> &str {
        "mcp-identity-progress"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.provider.erase(), self.identity.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let provider = ctx.require_at(&self.provider)?;
            let identity = ctx.require_at(&self.identity)?;
            self.cells
                .lock()
                .unwrap()
                .insert(identity.session_id(), provider);
            Ok(rutis::host::Effect::Done)
        })
    }
}

const MCP_NAME: &str = "mcp_docs_lookup_abc";
const MCP_SERVER: &str = "docs";
const MCP_TOOL: &str = "lookup/item";

fn declaration(name: &str, metadata: Option<(&str, Option<&str>)>) -> ToolDefinition {
    let mut metadata_value = Map::new();
    if let Some((server, original)) = metadata {
        metadata_value.insert("mcpServerId".into(), server.into());
        if let Some(original) = original {
            metadata_value.insert("mcpOriginalToolName".into(), original.into());
        }
    }
    let mut value = json!({
        "name": name,
        "description": "",
        "inputSchema": {},
        "source": "dynamic",
    });
    if name == MCP_NAME {
        value["risk"] = "execute_process".into();
    }
    if !metadata_value.is_empty() {
        value["metadata"] = Value::Object(metadata_value);
    }
    serde_json::from_value(value).expect("a tool declaration")
}

struct DeclaredTools;
impl ToolDriver for DeclaredTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            declaration(MCP_NAME, Some((MCP_SERVER, Some(MCP_TOOL)))),
            declaration("plain", None),
            declaration("half", Some((MCP_SERVER, None))),
        ]
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async { Ok(ToolResult::text("ok")) })
    }
}

struct StoredTools {
    mcp: bool,
}
impl ToolDriver for StoredTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            declaration("plain", None),
            declaration("half", Some((MCP_SERVER, None))),
        ];
        if self.mcp {
            tools.push(declaration(MCP_NAME, Some((MCP_SERVER, Some(MCP_TOOL)))));
        }
        tools
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async { Ok(ToolResult::text("ok")) })
    }
}

fn stored_config(store: &Store) -> (ServerConfig, std::path::PathBuf) {
    let mut config = store.config();
    let socket_dir = std::path::PathBuf::from("/tmp").join(format!(
        "msi2-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::create_dir_all(&socket_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    config.unix_path = Some(socket_dir.join("s.sock"));
    (config, socket_dir)
}

async fn launch_stored(
    tools: Arc<dyn ToolDriver>,
    config: ServerConfig,
    timeline: Arc<std::sync::Mutex<Option<Arc<dim_agent_runtime::Timeline>>>>,
) -> (RunningServer, dim_agent_runtime::Agent) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, tools);
    builder.require_feature(
        Feature::new("mcp-identity-timeline").branch("mcp-identity-timeline", move |names| {
            Ok(Box::new(CaptureTimeline::new(names, timeline.clone())?))
        }),
    );
    let server = serve(builder, config).await.unwrap();
    let agent = server.agent().unwrap();
    (server, agent)
}

fn record_configured(
    timeline: &dim_agent_runtime::Timeline,
    tools: Option<Vec<ToolDefinition>>,
    revision: &str,
) -> u64 {
    timeline
        .append(
            dim_agent_types::EventKind::ContextConfigured(dim_agent_types::ContextConfiguredData {
                timeline: "main".into(),
                revision: revision.into(),
                previous: None,
                prompt: None,
                settings: Box::new(dim_agent_types::ModelConfiguration {
                    provider_id: "mock".into(),
                    model_id: "mock".into(),
                    capability_snapshot: None,
                    tools,
                    tool_sources: Vec::new(),
                    config: None,
                    metadata: None,
                }),
                system: None,
                system_source: None,
            })
            .into(),
        )
        .unwrap()
        .sequence
}

struct Fixture {
    server: RunningServer,
    session: Session,
    client: Client,
    timeline: Arc<std::sync::Mutex<Option<Arc<dim_agent_runtime::Timeline>>>>,
    progress: ProgressCells,
}
impl Fixture {
    async fn new(version: u32, permitted: bool) -> Self {
        Self::new_with_features(version, permitted, true).await
    }

    async fn new_without_features(version: u32, permitted: bool) -> Self {
        Self::new_with_features(version, permitted, false).await
    }

    async fn new_with_features(version: u32, permitted: bool, features: bool) -> Self {
        let timeline = Arc::new(std::sync::Mutex::new(None));
        let capture = timeline.clone();
        let progress = ProgressCells::default();
        let progress_capture = progress.clone();
        let (server, _) = launch_with(
            Arc::new(DeclaredTools),
            ServerConfig::default(),
            move |builder| {
                builder.require_feature(
                    Feature::new("mcp-identity-timeline")
                        .branch("mcp-identity-timeline", move |names| {
                            Ok(Box::new(CaptureTimeline::new(names, capture.clone())?))
                        }),
                );
                builder.require_feature(Feature::new("mcp-identity-progress").branch(
                    "mcp-identity-progress",
                    move |names| {
                        Ok(Box::new(CaptureProgress::new(
                            names,
                            progress_capture.clone(),
                        )?))
                    },
                ));
            },
        )
        .await;
        let mut client = if features {
            Client::new_version(&server, false, version).await
        } else {
            Client::new_version_without_features(&server, false, version).await
        };
        let policy = if permitted {
            json!({"preset":"full-access"})
        } else {
            json!({"preset":"workspace-write"})
        };
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":std::env::temp_dir(),"tools":["branch","plain","half",MCP_NAME],"permissionPolicy":policy}),
            )
            .await;
        assert_ok(&created);
        let session = server
            .agent()
            .unwrap()
            .get_session(created["result"]["sessionId"].as_str().unwrap())
            .unwrap();
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId":session.id()}))
                .await,
        );
        Self {
            server,
            session,
            client,
            timeline,
            progress,
        }
    }
    fn progress_cell(&self) -> Arc<dim_agent_capabilities::model_provider::ModelProvider> {
        self.progress
            .lock()
            .unwrap()
            .get(self.session.id())
            .cloned()
            .expect("the branch progress provider")
    }
    fn append_configured_without_tools(&self) {
        let timeline = self
            .timeline
            .lock()
            .unwrap()
            .clone()
            .expect("the branch timeline");
        timeline
            .append(
                dim_agent_types::EventKind::ContextConfigured(
                    dim_agent_types::ContextConfiguredData {
                        timeline: "main".into(),
                        revision: "identity-rotation".into(),
                        previous: None,
                        prompt: None,
                        settings: Box::new(dim_agent_types::ModelConfiguration {
                            provider_id: "mock".into(),
                            model_id: "mock".into(),
                            capability_snapshot: None,
                            tools: None,
                            tool_sources: Vec::new(),
                            config: None,
                            metadata: None,
                        }),
                        system: None,
                        system_source: None,
                    },
                )
                .into(),
            )
            .unwrap();
    }
    fn append_configured(&self) {
        let timeline = self
            .timeline
            .lock()
            .unwrap()
            .clone()
            .expect("the branch timeline");
        timeline
            .append(
                dim_agent_types::EventKind::ContextConfigured(
                    dim_agent_types::ContextConfiguredData {
                        timeline: "main".into(),
                        revision: "identity-fixture".into(),
                        previous: None,
                        prompt: None,
                        settings: Box::new(dim_agent_types::ModelConfiguration {
                            provider_id: "mock".into(),
                            model_id: "mock".into(),
                            capability_snapshot: None,
                            tools: Some(vec![
                                declaration(MCP_NAME, Some((MCP_SERVER, Some(MCP_TOOL)))),
                                declaration("plain", None),
                                declaration("half", Some((MCP_SERVER, None))),
                            ]),
                            tool_sources: Vec::new(),
                            config: None,
                            metadata: None,
                        }),
                        system: None,
                        system_source: None,
                    },
                )
                .into(),
            )
            .unwrap();
    }
    async fn turn(&mut self, tool: &str) -> Vec<Value> {
        self.turn_on("main", tool).await
    }
    async fn turn_on(&mut self, branch: &str, tool: &str) -> Vec<Value> {
        assert_ok(
            &self
                .client
                .rpc(
                    "session.submit",
                    json!({"sessionId":self.session.id(),"branchId":branch,"text":format!("tool:{tool} {{}}")}),
                )
                .await,
        );
        assert_ok(
            &self
                .client
                .rpc(
                    "session.idle",
                    json!({"sessionId":self.session.id(),"branchId":branch}),
                )
                .await,
        );
        self.drain_turn().await
    }
    async fn drain_turn(&mut self) -> Vec<Value> {
        loop {
            if let Some(index) = self.client.notices.iter().position(|notice| {
                notice["method"] == "session.event"
                    && notice["params"]["event"]["type"] == "turn"
                    && notice["params"]["event"]["name"] == "end"
            }) {
                let drained: Vec<_> = self.client.notices.drain(..=index).collect();
                return drained
                    .into_iter()
                    .filter(|notice| notice["method"] == "session.event")
                    .collect();
            }
            let value = self.client.read("session.event").await;
            self.client.notices.push(value);
        }
    }
    async fn stop(self) {
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

fn event<'a>(events: &'a [Value], name: &str) -> &'a Value {
    events
        .iter()
        .find(|notice| notice["params"]["event"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} was not projected: {events:?}"))
        .get("params")
        .and_then(|params| params.get("event"))
        .expect("an event envelope")
}

fn expected() -> Value {
    json!({"serverId": MCP_SERVER, "toolName": MCP_TOOL})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v3_tool_projections_name_the_adopted_declaration() {
    let mut fixture = Fixture::new(3, true).await;
    fixture.append_configured();
    let events = fixture.turn(MCP_NAME).await;
    let start = event(&events, "tool-use-start");
    assert_eq!(start["data"]["mcp"], expected(), "{start}");
    let use_event = event(&events, "tool-use");
    assert_eq!(use_event["data"]["call"]["mcp"], expected(), "{use_event}");
    let batch = event(&events, "tool-call");
    assert_eq!(batch["data"]["calls"][0]["mcp"], expected(), "{batch}");
    let history = fixture
        .client
        .rpc(
            "session.history",
            json!({"sessionId":fixture.session.id(),"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let history_events = history["result"]["events"].as_array().unwrap();
    let configured = history_events
        .iter()
        .find(|event| event["type"] == "context" && event["name"] == "configured")
        .expect("the configured event is in history");
    let tools = configured["data"]["tools"].as_array().unwrap();
    let declared = tools
        .iter()
        .find(|tool| tool["name"] == MCP_NAME)
        .expect("the adopted declaration is projected");
    assert_eq!(declared["mcp"], expected(), "{configured}");
    assert_eq!(declared["source"], "dynamic");
    assert!(declared.get("inputSchema").is_none());
    assert!(declared.get("description").is_none());
    let history_use = history_events
        .iter()
        .find(|event| event["name"] == "tool-use")
        .expect("tool-use is in history");
    assert_eq!(
        history_use["data"]["call"]["mcp"],
        expected(),
        "{history_use}"
    );

    let call = &use_event["data"]["call"];
    let read = fixture
        .client
        .rpc(
            "session.tool.get",
            json!({
                "sessionId":fixture.session.id(),
                "branchId":"main",
                "requestId":use_event["data"]["request_id"],
                "callId":call["id"],
            }),
        )
        .await;
    assert_ok(&read);
    assert_eq!(read["result"]["call"]["call"]["mcp"], expected(), "{read}");

    fixture.append_configured_without_tools();
    fixture.turn(MCP_NAME).await;
    let history = fixture
        .client
        .rpc(
            "session.history",
            json!({"sessionId":fixture.session.id(),"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let uses: Vec<_> = history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["name"] == "tool-use")
        .collect();
    assert_eq!(uses.len(), 2, "{uses:?}");
    assert_eq!(uses[0]["data"]["call"]["mcp"], expected(), "{uses:?}");
    assert!(
        uses[1]["data"]["call"].get("mcp").is_none(),
        "a call after the rotation uses the newer declaration: {uses:?}"
    );

    fixture.append_configured();
    let head = fixture.session.sequence("main").unwrap();
    let created = fixture
        .client
        .rpc(
            "session.branch_create",
            json!({"sessionId":fixture.session.id(),"parentBranchId":"main","at":head,"prompt":"child work"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &fixture
            .client
            .rpc(
                "session.idle",
                json!({"sessionId":fixture.session.id(),"branchId":child}),
            )
            .await,
    );
    fixture.turn_on(&child, MCP_NAME).await;
    let child_history = fixture
        .client
        .rpc(
            "session.history",
            json!({"sessionId":fixture.session.id(),"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&child_history);
    let child_use = child_history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["name"] == "tool-use")
        .expect("the child call is in its history");
    assert_eq!(child_use["data"]["call"]["mcp"], expected(), "{child_use}");
    assert_ok(
        &fixture
            .client
            .rpc(
                "session.branch_end",
                json!({"sessionId":fixture.session.id(),"branchId":child}),
            )
            .await,
    );
    let ended_history = fixture
        .client
        .rpc(
            "session.history",
            json!({"sessionId":fixture.session.id(),"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&ended_history);
    let ended_use = ended_history["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["name"] == "tool-use")
        .expect("the ended child call is in its history");
    assert_eq!(ended_use["data"]["call"]["mcp"], expected(), "{ended_use}");

    fixture.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_mcp_and_incomplete_metadata_carry_no_identity() {
    let mut fixture = Fixture::new(3, true).await;
    for tool in ["plain", "half"] {
        let events = fixture.turn(tool).await;
        for projected in [
            event(&events, "tool-use-start"),
            event(&events, "tool-use"),
            event(&events, "tool-call"),
        ] {
            assert!(
                !serde_json::to_string(projected)
                    .unwrap()
                    .contains("\"mcp\""),
                "{tool}: {projected}"
            );
        }
    }
    fixture.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_progress_tools_name_the_identity() {
    let mut fixture = Fixture::new(3, true).await;
    let cell = fixture.progress_cell();
    let mut progress = dim_agent_capabilities::model_provider::ModelProgress {
        tools: vec![dim_agent_capabilities::model_provider::ToolProgress {
            call_id: "call".into(),
            name: MCP_NAME.into(),
            arguments: "{".into(),
        }],
        ..Default::default()
    };
    dim_agent_capabilities::model_provider::set_progress_for_test(&cell, progress.clone());
    let notice = loop {
        let notice = fixture.client.notice("session.model.progress").await;
        if !notice["params"]["tools"].as_array().unwrap().is_empty() {
            break notice;
        }
    };
    assert_eq!(notice["params"]["tools"][0]["mcp"], expected(), "{notice}");

    progress.tools[0].name = "plain".into();
    dim_agent_capabilities::model_provider::set_progress_for_test(&cell, progress);
    let notice = loop {
        let notice = fixture.client.notice("session.model.progress").await;
        if !notice["params"]["tools"].as_array().unwrap().is_empty() {
            break notice;
        }
    };
    assert!(
        !serde_json::to_string(&notice).unwrap().contains("\"mcp\""),
        "{notice}"
    );
    fixture.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unopted_connection_keeps_the_strict_v3_shape() {
    for version in [3, 4] {
        let mut fixture = Fixture::new_without_features(version, false).await;
        fixture.append_configured();
        fixture
            .client
            .send(
                "session.submit",
                json!({"sessionId":fixture.session.id(),"branchId":"main","text":format!("tool:{MCP_NAME} {{}}")}),
            )
            .await;
        let request = fixture.client.notice("approval.request").await;
        assert_eq!(request["params"]["call"]["name"], MCP_NAME, "{request}");
        assert!(
            request["params"]["call"].get("mcp").is_none(),
            "unopted approval: {request}"
        );
        serde_json::from_value::<dim_agent_types::ApprovalCallData>(
            request["params"]["call"].clone(),
        )
        .expect("a base v3 decoder reads the approval call");
        let request_id = request["params"]["requestId"].as_str().unwrap().to_owned();
        assert_ok(
            &fixture
                .client
                .rpc(
                    "approval.respond",
                    json!({"sessionId":fixture.session.id(),"branchId":"main","requestId":request_id,"decision":"allow"}),
                )
                .await,
        );
        assert_ok(
            &fixture
                .client
                .rpc(
                    "session.idle",
                    json!({"sessionId":fixture.session.id(),"branchId":"main"}),
                )
                .await,
        );
        let events = fixture.drain_turn().await;
        for event in &events {
            match event["name"].as_str().unwrap_or("") {
                "tool-use-start" => {
                    serde_json::from_value::<dim_agent_types::ToolUseStartData>(
                        event["data"].clone(),
                    )
                    .expect("a base v3 decoder reads tool-use-start");
                }
                "tool-use" => {
                    serde_json::from_value::<dim_agent_types::ToolUseData>(event["data"].clone())
                        .expect("a base v3 decoder reads tool-use");
                }
                "tool-call" => {
                    serde_json::from_value::<dim_agent_types::ToolCallData>(event["data"].clone())
                        .expect("a base v3 decoder reads tool-call");
                }
                _ => {}
            }
        }
        let use_event = event(&events, "tool-use");
        let read = fixture
            .client
            .rpc(
                "session.tool.get",
                json!({"sessionId":fixture.session.id(),"branchId":"main","requestId":use_event["data"]["request_id"],"callId":use_event["data"]["call"]["id"]}),
            )
            .await;
        assert_ok(&read);
        assert!(
            read["result"]["call"]["call"].get("mcp").is_none(),
            "unopted tool.get: {read}"
        );
        let history = fixture
            .client
            .rpc(
                "session.history",
                json!({"sessionId":fixture.session.id(),"branchId":"main","after":0,"limit":256}),
            )
            .await;
        assert_ok(&history);
        for event in history["result"]["events"].as_array().unwrap() {
            match event["name"].as_str() {
                Some("tool-use-start") => {
                    assert!(event["data"].get("mcp").is_none());
                    serde_json::from_value::<dim_agent_types::ToolUseStartData>(
                        event["data"].clone(),
                    )
                    .expect("a base v3 decoder reads historical tool-use-start");
                }
                Some("tool-use") => {
                    assert!(event["data"]["call"].get("mcp").is_none());
                    serde_json::from_value::<dim_agent_types::ToolUseData>(event["data"].clone())
                        .expect("a base v3 decoder reads historical tool-use");
                }
                Some("tool-call") => {
                    for call in event["data"]["calls"].as_array().unwrap() {
                        assert!(call.get("mcp").is_none());
                    }
                }
                _ => {}
            }
        }
        for event in history["result"]["events"].as_array().unwrap() {
            match event["name"].as_str() {
                Some("tool-use-start") => {
                    serde_json::from_value::<dim_agent_types::ToolUseStartData>(
                        event["data"].clone(),
                    )
                    .expect("a base v3 decoder reads historical tool-use-start");
                }
                Some("tool-use") => {
                    serde_json::from_value::<dim_agent_types::ToolUseData>(event["data"].clone())
                        .expect("a base v3 decoder reads historical tool-use");
                }
                Some("tool-call") => {
                    serde_json::from_value::<dim_agent_types::ToolCallData>(event["data"].clone())
                        .expect("a base v3 decoder reads historical tool-call");
                }
                _ => {}
            }
        }
        let configured = history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["type"] == "context" && event["name"] == "configured")
            .expect("the configured event is in history");
        assert!(
            configured["data"].get("tools").is_none(),
            "unopted configured: {configured}"
        );
        let cell = fixture.progress_cell();
        dim_agent_capabilities::model_provider::set_progress_for_test(
            &cell,
            dim_agent_capabilities::model_provider::ModelProgress {
                tools: vec![dim_agent_capabilities::model_provider::ToolProgress {
                    call_id: "call".into(),
                    name: MCP_NAME.into(),
                    arguments: "{".into(),
                }],
                ..Default::default()
            },
        );
        let progress = loop {
            let notice = fixture.client.notice("session.model.progress").await;
            if !notice["params"]["tools"].as_array().unwrap().is_empty() {
                break notice;
            }
        };
        assert!(
            !serde_json::to_string(&progress)
                .unwrap()
                .contains("\"mcp\""),
            "unopted progress: {progress}"
        );
        fixture.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_projection_has_no_mcp_or_tools() {
    let mut fixture = Fixture::new(2, true).await;
    let events = fixture.turn(MCP_NAME).await;
    for name in ["tool-use", "tool-call"] {
        let projected = event(&events, name);
        assert!(
            !serde_json::to_string(projected)
                .unwrap()
                .contains("\"mcp\""),
            "{projected}"
        );
    }
    assert!(
        !events
            .iter()
            .any(|notice| notice["params"]["event"]["name"] == "tool-use-start"),
        "tool-use-start is a v3 fact"
    );
    fixture.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_and_attach_replay_name_the_identity() {
    let mut fixture = Fixture::new(3, false).await;
    assert_ok(
        &fixture
            .client
            .rpc(
                "session.submit",
                json!({"sessionId":fixture.session.id(),"branchId":"main","text":format!("tool:{MCP_NAME} {{}}")}),
            )
            .await,
    );
    let live = fixture.client.notice("approval.request").await;
    assert_eq!(live["params"]["call"]["mcp"], expected(), "{live}");

    let mut reconnect = Client::new_version(&fixture.server, true, 3).await;
    assert_ok(
        &reconnect
            .rpc("session.attach", json!({"sessionId":fixture.session.id()}))
            .await,
    );
    let replayed = reconnect.notice("approval.request").await;
    assert_eq!(replayed["params"], live["params"], "{replayed}");

    assert_ok(
        &fixture
            .client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId":fixture.session.id(),
                    "branchId":"main",
                    "requestId":live["params"]["requestId"],
                    "decision":"allow",
                }),
            )
            .await,
    );
    let events = fixture.drain_turn().await;
    assert_eq!(
        event(&events, "tool-use")["data"]["call"]["mcp"],
        expected()
    );
    drop(reconnect);
    fixture.stop().await;
}

fn tool_uses(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["name"] == "tool-use")
        .collect()
}

async fn call_on(client: &mut Client, session: &Session, branch: &str, tool: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session.id(),"branchId":branch,"text":format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session.id(),"branchId":branch}),
            )
            .await,
    );
}

async fn display_page(client: &mut Client, params: Value) -> Value {
    let reply = client.rpc("session.history.display", params).await;
    assert_ok(&reply);
    reply
}

async fn read_tool(
    client: &mut Client,
    session: &Session,
    branch: &str,
    use_event: &Value,
) -> Value {
    let read = client
        .rpc(
            "session.tool.get",
            json!({
                "sessionId":session.id(),
                "branchId":branch,
                "requestId":use_event["data"]["request_id"],
                "callId":use_event["data"]["call"]["id"],
            }),
        )
        .await;
    assert_ok(&read);
    read
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_without_the_mcp_entry_keeps_persisted_identity() {
    let store = Store::new();
    let timeline = Arc::new(std::sync::Mutex::new(None));
    let (config, socket_dir) = stored_config(&store);
    let (server, agent) = launch_stored(
        Arc::new(StoredTools { mcp: true }),
        config.clone(),
        timeline.clone(),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["branch","plain","half",MCP_NAME],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let timeline = timeline.lock().unwrap().clone().unwrap();
    record_configured(
        &timeline,
        Some(vec![
            declaration(MCP_NAME, Some((MCP_SERVER, Some(MCP_TOOL)))),
            declaration("plain", None),
            declaration("half", Some((MCP_SERVER, None))),
        ]),
        "restart-mcp",
    );
    call_on(&mut client, &session, "main", MCP_NAME).await;
    let first_history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&first_history);
    let first = tool_uses(first_history["result"]["events"].as_array().unwrap())[0].clone();
    let first_sequence = first["sequence"].as_u64().unwrap();
    assert_eq!(first["data"]["call"]["mcp"], expected(), "{first}");
    for params in [
        json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        json!({"sessionId":id,"branchId":"main","tail":true,"transcript":true,"limit":64}),
        json!({"sessionId":id,"branchId":"main","before":first_sequence + 1,"limit":64}),
    ] {
        let page = display_page(&mut client, params).await;
        assert_eq!(
            tool_uses(page["result"]["items"].as_array().unwrap())[0]["data"]["call"]["mcp"],
            expected(),
            "{page}"
        );
    }
    assert_eq!(
        read_tool(&mut client, &session, "main", &first).await["result"]["call"]["call"]["mcp"],
        expected()
    );

    record_configured(&timeline, None, "restart-rotated");
    call_on(&mut client, &session, "main", MCP_NAME).await;
    let rotated = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&rotated);
    let uses = tool_uses(rotated["result"]["events"].as_array().unwrap());
    let uses = uses
        .iter()
        .map(|use_event| (*use_event).clone())
        .collect::<Vec<_>>();
    assert_eq!(uses.len(), 2, "{rotated}");
    assert_eq!(uses[0]["data"]["call"]["mcp"], expected(), "{rotated}");
    assert!(uses[1]["data"]["call"].get("mcp").is_none(), "{rotated}");

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_stored(
        Arc::new(StoredTools { mcp: false }),
        config,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = agent.get_session(&id).unwrap();
    let restored = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&restored);
    let events = restored["result"]["events"].as_array().unwrap();
    let restored_uses = tool_uses(events);
    assert_eq!(restored_uses.len(), 2, "{restored}");
    assert_eq!(
        restored_uses[0]["data"]["call"]["mcp"],
        expected(),
        "{restored}"
    );
    assert!(
        restored_uses[1]["data"]["call"].get("mcp").is_none(),
        "{restored}"
    );
    let first = restored_uses[0].clone();
    let second = restored_uses[1].clone();
    assert_eq!(
        read_tool(&mut client, &session, "main", &first).await["result"]["call"]["call"]["mcp"],
        expected()
    );
    assert!(
        read_tool(&mut client, &session, "main", &second).await["result"]["call"]["call"]
            .get("mcp")
            .is_none()
    );
    let page = display_page(
        &mut client,
        json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
    )
    .await;
    assert_eq!(
        tool_uses(page["result"]["items"].as_array().unwrap())[0]["data"]["call"]["mcp"],
        expected(),
        "{page}"
    );
    let page = display_page(
        &mut client,
        json!({"sessionId":id,"branchId":"main","tail":true,"transcript":true,"limit":64}),
    )
    .await;
    assert!(
        tool_uses(page["result"]["items"].as_array().unwrap())
            .last()
            .unwrap()["data"]["call"]
            .get("mcp")
            .is_none(),
        "the latest turn is the rotated call: {page}"
    );
    let page = display_page(
        &mut client,
        json!({"sessionId":id,"branchId":"main","before":first_sequence + 1,"limit":64}),
    )
    .await;
    assert_eq!(
        tool_uses(page["result"]["items"].as_array().unwrap())[0]["data"]["call"]["mcp"],
        expected(),
        "{page}"
    );

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&store.0).unwrap();
    std::fs::remove_dir_all(&socket_dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_fork_and_ended_lines_keep_identity_after_a_restart() {
    let store = Store::new();
    let timeline = Arc::new(std::sync::Mutex::new(None));
    let (config, socket_dir) = stored_config(&store);
    let (server, agent) = launch_stored(
        Arc::new(StoredTools { mcp: true }),
        config.clone(),
        timeline.clone(),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["branch","plain","half",MCP_NAME],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let timeline = timeline.lock().unwrap().clone().unwrap();
    record_configured(
        &timeline,
        Some(vec![declaration(
            MCP_NAME,
            Some((MCP_SERVER, Some(MCP_TOOL))),
        )]),
        "descendant-mcp",
    );
    call_on(&mut client, &session, "main", MCP_NAME).await;
    let head = session.sequence("main").unwrap();
    let child = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":head,"prompt":"child work"}),
        )
        .await;
    assert_ok(&child);
    let child = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    call_on(&mut client, &session, &child, MCP_NAME).await;
    let forked = client
        .rpc("session.fork", json!({"sessionId":id,"at":head}))
        .await;
    assert_ok(&forked);
    let forked = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );

    let directory = client
        .rpc("session.branches", json!({"sessionId":id}))
        .await;
    assert_ok(&directory);
    let ended = directory["result"]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["branchId"] == child)
        .unwrap();
    let cursor = json!({"sessionId":id,"branchId":child,"after":0,"through":ended["head"]});

    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_stored(
        Arc::new(StoredTools { mcp: false }),
        config,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let stored = client.rpc("session.history.static", cursor).await;
    assert_ok(&stored);
    assert!(agent.get_session(&id).is_none());
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let child_history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&child_history);
    let child_events = child_history["result"]["events"].as_array().unwrap();
    assert_eq!(
        stored["result"]["events"],
        child_history["result"]["events"]
    );
    let child_use = tool_uses(child_events)[0].clone();
    assert_eq!(
        child_use["data"]["call"]["mcp"],
        expected(),
        "{child_history}"
    );
    let child_display = client
        .rpc(
            "session.history.display",
            json!({"sessionId":id,"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&child_display);
    assert_eq!(
        tool_uses(child_display["result"]["items"].as_array().unwrap())[0]["data"]["call"]["mcp"],
        expected(),
        "{child_display}"
    );
    let session = agent.get_session(&id).unwrap();
    assert_eq!(
        read_tool(&mut client, &session, &child, &child_use).await["result"]["call"]["call"]["mcp"],
        expected()
    );
    let mut fork_client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &fork_client
            .rpc("session.attach", json!({"sessionId":forked}))
            .await,
    );
    let fork_display = fork_client
        .rpc(
            "session.history.display",
            json!({"sessionId":forked,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&fork_display);
    assert_eq!(
        tool_uses(fork_display["result"]["items"].as_array().unwrap())[0]["data"]["call"]["mcp"],
        expected(),
        "{fork_display}"
    );

    drop(fork_client);
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&store.0).unwrap();
    std::fs::remove_dir_all(&socket_dir).unwrap();
}

fn counted_rows(statistics: &[dim_app_server::storage::QueryStatementStats]) -> i64 {
    statistics
        .iter()
        .filter(|statement| statement.stage != "selected_events")
        .map(|statement| statement.rows as i64)
        .sum()
}

async fn fixed_window_query_steps(
    old_pages: usize,
    calls: usize,
    transcript: bool,
) -> (i64, Value) {
    let store = Store::new();
    let timeline = Arc::new(std::sync::Mutex::new(None));
    let (config, socket_dir) = stored_config(&store);
    let (server, agent) = launch_stored(
        Arc::new(StoredTools { mcp: true }),
        config,
        timeline.clone(),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["branch","plain","half",MCP_NAME],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let timeline = timeline.lock().unwrap().clone().unwrap();
    for index in 0..old_pages {
        record_configured(
            &timeline,
            Some(vec![declaration(
                MCP_NAME,
                Some(("old-server", Some("old-tool"))),
            )]),
            &format!("old-{index}"),
        );
    }
    record_configured(
        &timeline,
        Some(vec![declaration(
            MCP_NAME,
            Some((MCP_SERVER, Some(MCP_TOOL))),
        )]),
        "adopted",
    );
    for _ in 0..calls {
        call_on(&mut client, &session, "main", MCP_NAME).await;
    }
    let storage = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    storage.timeline_diagnostics().record_query_statistics();
    let display = client
        .rpc(
            "session.history.display",
            json!({"sessionId":id,"branchId":"main","tail":true,"transcript":transcript,"limit":32}),
        )
        .await;
    assert_ok(&display);
    let steps = counted_rows(&storage.timeline_diagnostics().take_query_statistics());
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&store.0).unwrap();
    std::fs::remove_dir_all(socket_dir).unwrap();
    (steps, display)
}

#[derive(Clone, Copy, Debug)]
enum IdentityPage {
    Transcript,
    Tail,
    Window,
    Forward,
}

impl IdentityPage {
    fn request(self, session: &str) -> Value {
        match self {
            Self::Transcript => {
                json!({"sessionId":session,"branchId":"main","tail":true,"transcript":true,"limit":32})
            }
            Self::Tail => json!({"sessionId":session,"branchId":"main","tail":true,"limit":512}),
            Self::Window => json!({"sessionId":session,"branchId":"main","limit":512}),
            Self::Forward => json!({"sessionId":session,"branchId":"main","after":0,"limit":512}),
        }
    }
}

const GAP_NAME: &str = "mcp_docs_gap_def";

async fn call_marked(client: &mut Client, session: &Session, tool: &str, marker: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session.id(),"branchId":"main","text":format!("tool:{tool} {{\"marker\":\"{marker}\"}}")}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":session.id(),"branchId":"main"}),
            )
            .await,
    );
}

struct GapTools;
impl ToolDriver for GapTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            declaration(MCP_NAME, Some(("left", Some("left-tool")))),
            declaration(GAP_NAME, Some(("right", Some("right-tool")))),
            declaration("plain", None),
            declaration("half", Some(("docs", None))),
        ]
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async { Ok(ToolResult::text("ok")) })
    }
}

fn gap_declaration(name: &str, server: &'static str, tool: &'static str) -> Vec<ToolDefinition> {
    vec![declaration(name, Some((server, Some(tool))))]
}

async fn gap_window_steps(gap: usize, page: IdentityPage) -> (i64, Value) {
    let store = Store::new();
    let timeline = Arc::new(std::sync::Mutex::new(None));
    let (config, socket_dir) = stored_config(&store);
    let (server, agent) = launch_stored(Arc::new(GapTools), config, timeline.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["branch","plain","half",MCP_NAME,GAP_NAME],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let timeline = timeline.lock().unwrap().clone().unwrap();
    record_configured(
        &timeline,
        Some(gap_declaration(MCP_NAME, "left", "left-tool")),
        "left",
    );
    call_marked(&mut client, &session, MCP_NAME, "first").await;
    for index in 0..gap {
        record_configured(
            &timeline,
            Some(gap_declaration(GAP_NAME, "right", "right-tool")),
            &format!("gap-{index}"),
        );
    }
    call_marked(&mut client, &session, GAP_NAME, "second").await;
    let storage = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    storage.timeline_diagnostics().record_query_statistics();
    let display = client
        .rpc("session.history.display", page.request(&id))
        .await;
    assert_ok(&display);
    let steps = counted_rows(&storage.timeline_diagnostics().take_query_statistics());
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&store.0).unwrap();
    std::fs::remove_dir_all(&socket_dir).unwrap();
    (steps, display)
}

fn expected_gap_identity(marker: &str) -> Value {
    match marker {
        "first" => json!({"serverId":"left","toolName":"left-tool"}),
        "second" => json!({"serverId":"right","toolName":"right-tool"}),
        other => panic!("unexpected call marker {other}"),
    }
}

const FIRST_ADOPTED_SERVER: &str = "first-adopted-server";
const FIRST_ADOPTED_TOOL: &str = "first-adopted-tool";

fn expected_first_adoption() -> Value {
    json!({"serverId": FIRST_ADOPTED_SERVER, "toolName": FIRST_ADOPTED_TOOL})
}

struct FirstAdoptionTools;
impl ToolDriver for FirstAdoptionTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            declaration(
                MCP_NAME,
                Some((FIRST_ADOPTED_SERVER, Some(FIRST_ADOPTED_TOOL))),
            ),
            declaration("plain", None),
        ]
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async { Ok(ToolResult::text("ok")) })
    }
}

async fn first_adoption_steps(gap: usize, page: IdentityPage) -> (i64, Value, Value) {
    let store = Store::new();
    let timeline = Arc::new(std::sync::Mutex::new(None));
    let (config, socket_dir) = stored_config(&store);
    let (server, agent) =
        launch_stored(Arc::new(FirstAdoptionTools), config, timeline.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["plain",MCP_NAME],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let timeline = timeline.lock().unwrap().clone().unwrap();
    call_marked(&mut client, &session, "plain", "first").await;
    let before = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&before);
    assert!(
        !before["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "context" && event["name"] == "configured"),
        "the first call ran before any adopted configuration: {before}"
    );
    let mut after_configuration = 0;
    for index in 0..gap {
        after_configuration = record_configured(
            &timeline,
            Some(gap_declaration(
                MCP_NAME,
                FIRST_ADOPTED_SERVER,
                FIRST_ADOPTED_TOOL,
            )),
            &format!("first-adopted-{index}"),
        );
    }
    call_marked(&mut client, &session, MCP_NAME, "second").await;
    let separate = client
        .rpc(
            "session.history.display",
            json!({"sessionId":id,"branchId":"main","after":after_configuration,"limit":512}),
        )
        .await;
    assert_ok(&separate);
    let storage = server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap();
    storage.timeline_diagnostics().record_query_statistics();
    let display = client
        .rpc("session.history.display", page.request(&id))
        .await;
    assert_ok(&display);
    let rows = counted_rows(&storage.timeline_diagnostics().take_query_statistics());
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&store.0).unwrap();
    std::fs::remove_dir_all(&socket_dir).unwrap();
    (rows, display, separate)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fixed_window_reads_only_the_configurations_its_calls_adopt() {
    let mut rows = Vec::new();
    for page in [
        IdentityPage::Transcript,
        IdentityPage::Tail,
        IdentityPage::Window,
        IdentityPage::Forward,
    ] {
        let (short, short_display) = gap_window_steps(2, page).await;
        let (long, long_display) = gap_window_steps(300, page).await;
        println!("{page:?}: short={short}, long={long}");
        rows.push((page, short, long, short_display, long_display));
    }
    for (page, short, long, short_display, long_display) in rows {
        assert!(
            long <= short,
            "{page:?}: a 300-row gap changed the configuration rows a fixed window reads: short={short}, long={long}"
        );
        for (size, display) in [("short", &short_display), ("long", &long_display)] {
            let uses = tool_uses(display["result"]["items"].as_array().unwrap());
            assert_eq!(
                uses.len(),
                2,
                "{page:?} {size}: both calls stay in the fixed page: {display}"
            );
            for event in uses {
                let marker = event["data"]["call"]["input"]["marker"]
                    .as_str()
                    .expect("call marker");
                assert_eq!(
                    event["data"]["call"]["mcp"],
                    expected_gap_identity(marker),
                    "{page:?} {size}: {event}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recent_transcript_window_does_not_read_older_configuration_pages() {
    let (short, _) = fixed_window_query_steps(0, 4, true).await;
    let (long, _) = fixed_window_query_steps(300, 4, true).await;
    assert!(
        long <= short,
        "300 older configurations changed the rows a recent transcript window reads: short={short}, long={long}"
    );
    assert_eq!(
        long, 1,
        "the fixed window reads its start predecessor once: short={short}, long={long}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recent_tail_window_does_not_read_older_configuration_pages() {
    let (short, _) = fixed_window_query_steps(0, 4, false).await;
    let (long, display) = fixed_window_query_steps(300, 4, false).await;
    assert!(
        long <= short,
        "300 older configurations changed the rows a recent tail window reads: short={short}, long={long}"
    );
    assert_eq!(
        long, 1,
        "the fixed tail window reads its start predecessor once: short={short}, long={long}"
    );
    let uses = tool_uses(display["result"]["items"].as_array().unwrap());
    assert!(!uses.is_empty(), "{display}");
    for event in uses {
        assert_eq!(event["data"]["call"]["mcp"], expected(), "{display}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_spanning_the_first_adopted_configuration_names_the_later_call() {
    let mut rows = Vec::new();
    for page in [
        IdentityPage::Transcript,
        IdentityPage::Tail,
        IdentityPage::Window,
        IdentityPage::Forward,
    ] {
        let (short, short_display, short_separate) = first_adoption_steps(2, page).await;
        let (long, long_display, long_separate) = first_adoption_steps(300, page).await;
        let second = |display: &Value| {
            tool_uses(display["result"]["items"].as_array().unwrap())
                .into_iter()
                .nth(1)
                .and_then(|event| event["data"]["call"].get("mcp"))
                .map_or_else(|| "none".to_owned(), Value::to_string)
        };
        println!(
            "{page:?}: short={short}, long={long}, second short={} long={}",
            second(&short_display),
            second(&long_display)
        );
        rows.push((
            page,
            short,
            long,
            short_display,
            long_display,
            short_separate,
            long_separate,
        ));
    }
    for (page, short, long, short_display, long_display, short_separate, long_separate) in rows {
        assert!(
            long <= short,
            "{page:?}: a 300-row configuration gap changed the rows the page reads: short={short}, long={long}"
        );
        for (size, display, separate) in [
            ("short", &short_display, &short_separate),
            ("long", &long_display, &long_separate),
        ] {
            let separate_uses = tool_uses(separate["result"]["items"].as_array().unwrap());
            assert_eq!(
                separate_uses.len(),
                1,
                "{page:?} {size}: the separate read holds the later call: {separate}"
            );
            let separate_identity = &separate_uses[0]["data"]["call"]["mcp"];
            assert_eq!(
                *separate_identity,
                expected_first_adoption(),
                "{page:?} {size}: the separate read names the adopted configuration: {separate}"
            );
            let uses = tool_uses(display["result"]["items"].as_array().unwrap());
            assert_eq!(
                uses.len(),
                2,
                "{page:?} {size}: both calls stay in the page: {display}"
            );
            assert_eq!(
                uses[0]["data"]["call"]["input"]["marker"], "first",
                "{page:?} {size}: the page starts with the earlier call: {display}"
            );
            assert_eq!(
                uses[1]["data"]["call"]["input"]["marker"], "second",
                "{page:?} {size}: the page holds the later call: {display}"
            );
            assert!(
                uses[0]["data"]["call"].get("mcp").is_none(),
                "{page:?} {size}: the call before the first configuration has no identity: {display}"
            );
            let same_page_identity = uses[1]["data"]["call"].get("mcp").unwrap_or_else(|| {
                panic!(
                    "{page:?} {size}: the call after the first adopted configuration lost the identity of the separate read: {display}"
                )
            });
            assert_eq!(
                serde_json::to_vec(same_page_identity).unwrap(),
                serde_json::to_vec(separate_identity).unwrap(),
                "{page:?} {size}: the page and the separate read name the same identity: {display}"
            );
        }
    }
}
