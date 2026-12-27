use super::*;
use dim_agent_capabilities::{
    context::methods::ContextMethodsPlugin,
    context::model::window_facts,
    defaults::adapters::DefaultPrepareModelPlugin,
    host::{
        CompactionStrategy, CompactionStrategyHost, ContextModel, ContextModelHost,
        IdentityContext, ModelChunk, ModelDriver, ModelHost, ModelStopReason, ModelStream,
        PrepareContextHost, ResolveContextModel,
    },
};
use dim_agent_runtime::SessionConfig;
use dim_agent_runtime::SessionLines;
use std::sync::Arc;

#[derive(Default)]
struct CodeModeModel(std::sync::Mutex<Option<Arc<dim_agent_types::ModelRequest>>>);

impl ModelDriver for CodeModeModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: dim_agent_capabilities::host::ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let results = request
            .messages
            .iter()
            .filter(|message| message.role == dim_agent_types::Role::ToolResult)
            .count();
        let answered = results > 0;
        if answered {
            *self.0.lock().unwrap() = Some(request.clone());
            assert_eq!(
                results, 1,
                "the child tool result leaked into the model context"
            );
        }
        let chunks = if answered {
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "done".into(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id: "done".into(),
                    reason: ModelStopReason::EndTurn,
                }),
            ]
        } else {
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "codemode".into(),
                }),
                Ok(ModelChunk::ToolStart {
                    id: "c1".into(),
                    name: "run_js".into(),
                }),
                Ok(ModelChunk::ToolUse(dim_agent_types::ToolCall {
                    id: "c1".into(),
                    name: "run_js".into(),
                    input: serde_json::from_value(json!({
                        "code": r#"const value = await tools.call("echo", {text: "live"}); return value;"#
                    }))
                    .expect("codemode input"),
                })),
                Ok(ModelChunk::MessageStop {
                    message_id: "codemode".into(),
                    reason: ModelStopReason::ToolUse,
                }),
            ]
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct UsageResolver;
impl ResolveContextModel for UsageResolver {
    fn resolve(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        Box::pin(async move { Ok(window_facts(1_000_000, 64., &request)) })
    }
}

impl CompactionStrategy for UsageResolver {
    fn name(&self) -> &str {
        "fixture"
    }
    fn replacement_size(&self, _: &dyn ContextModel, _: f64) -> f64 {
        0.
    }
    fn compact(
        &self,
        _: dim_agent_capabilities::host::CompactionInput,
        _: CancellationToken,
    ) -> HostFuture<'_, dim_agent_capabilities::host::StrategyOutcome> {
        Box::pin(async {
            Err(dim_agent_capabilities::host::HostError::failed(
                "the CodeMode fixture fits without compaction",
            ))
        })
    }
}

async fn launch_codemode_with_defaults(tools: Option<Vec<String>>) -> RunningServer {
    launch_codemode_with_model(tools, Arc::new(CodeModeModel::default())).await
}

async fn launch_codemode_with_model(
    tools: Option<Vec<String>>,
    model: Arc<CodeModeModel>,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    builder
        .session_value(Arc::new(
            dim_agent_capabilities::history::HistoryRenderer::default(),
        ))
        .process_value(Arc::new(ModelHost(model)))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(UsageResolver)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(
            UsageResolver,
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
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_codemode::install(&mut builder);
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-server-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("a socket directory under /tmp");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            session_defaults: SessionConfig {
                tools,
                ..Default::default()
            },
            ..Default::default()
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

async fn launch_codemode_with_model_and_tools(
    tools: Option<Vec<String>>,
    model: Arc<dyn ModelDriver>,
    driver: Arc<dyn ToolDriver>,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    builder
        .session_value(Arc::new(
            dim_agent_capabilities::history::HistoryRenderer::default(),
        ))
        .process_value(Arc::new(ModelHost(model)))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(UsageResolver)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(
            UsageResolver,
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
    defaults::tool_host(&mut builder, driver);
    dim_app_server::collaboration::install(&mut builder);
    dim_codemode::install(&mut builder);
    serve(
        builder,
        ServerConfig {
            unix_path: Some(std::path::PathBuf::from("/tmp").join(format!(
                "dim-server-test-{}/server.sock",
                uuid::Uuid::new_v4()
            ))),
            session_defaults: SessionConfig {
                tools,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_product_style_app_server_runs_codemode_and_writes_child_facts() {
    let model = Arc::new(CodeModeModel::default());
    let server = launch_codemode_with_model(SessionConfig::default().tools, model.clone()).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["run_js","echo"],"toolMode":"codemode"}),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let loaded = server.agent().unwrap().get_session(&session).unwrap();
    loaded
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: "echo".into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"run"}),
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
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    let outer = events
        .iter()
        .find(|event| {
            event["type"] == "step"
                && event["name"] == "tool-result"
                && event["data"]["results"][0]["call_id"] == "c1"
        })
        .expect("the outer codemode result");
    assert_eq!(
        outer["data"]["results"][0]["result"]["content"],
        "{\"content\":\"live\"}"
    );
    let child = events
        .iter()
        .find(|event| {
            event["type"] == "step"
                && event["name"] == "tool-call"
                && event["parent_call_id"] == "c1"
        })
        .expect("the child echo batch");
    assert_eq!(child["data"]["calls"][0]["name"], "echo");
    let mut request = model.0.lock().unwrap().as_ref().unwrap().as_ref().clone();
    let usage = client
        .rpc(
            "session.context.usage",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await;
    assert_ok(&usage);
    let context = dim_agent_capabilities::history::HistoryRenderer::default()
        .context(
            loaded.line_of("main").unwrap().timeline(),
            usage["result"]["through"].as_u64().unwrap(),
        )
        .await
        .unwrap();
    request.messages = dim_agent_capabilities::history::context_messages(
        &context,
        &dim_agent_capabilities::history::project_context_history(&context).unwrap(),
    );
    let expected = window_facts(1_000_000, 64., &request).count_tokens(&request);
    assert_eq!(
        usage["result"]["estimatedInputTokens"].as_f64().unwrap(),
        expected,
        "numeric usage matches the actual model request, excluding child execution facts"
    );

    let updated = client
        .rpc(
            "session.tool_mode.update",
            json!({"sessionId":session,"mode":"normal"}),
        )
        .await;
    assert_ok(&updated);
    assert_eq!(updated["result"]["effective"], "normal", "{updated}");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"plain"}),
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
    let mut request = model.0.lock().unwrap().as_ref().unwrap().as_ref().clone();
    let names: Vec<_> = request
        .tools
        .as_ref()
        .expect("the normal request declares tools")
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    assert_eq!(names, ["echo"], "the switch declares only normal's tools");
    let usage = client
        .rpc(
            "session.context.usage",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await;
    assert_ok(&usage);
    let context = dim_agent_capabilities::history::HistoryRenderer::default()
        .context(
            loaded.line_of("main").unwrap().timeline(),
            usage["result"]["through"].as_u64().unwrap(),
        )
        .await
        .unwrap();
    request.messages = dim_agent_capabilities::history::context_messages(
        &context,
        &dim_agent_capabilities::history::project_context_history(&context).unwrap(),
    );
    let expected = window_facts(1_000_000, 64., &request).count_tokens(&request);
    assert_eq!(
        usage["result"]["estimatedInputTokens"].as_f64().unwrap(),
        expected,
        "a mode-only change reprices the visible declarations"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v3_default_all_tools_session_does_not_mount_codemode() {
    let server = launch_codemode_with_defaults(None).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd":std::env::temp_dir()}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    assert!(
        session
            .config()
            .excluded_tools
            .iter()
            .any(|name| name == "run_js"),
        "a pre-v4 all-tools Session must exclude codemode"
    );
    server.shutdown();
    server.join().await.unwrap();
}

struct DelegatedModel(&'static str);
impl ModelDriver for DelegatedModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: dim_agent_capabilities::host::ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let answered = request
            .messages
            .iter()
            .any(|message| message.role == dim_agent_types::Role::ToolResult);
        let chunks = if answered {
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "done".into(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id: "done".into(),
                    reason: ModelStopReason::EndTurn,
                }),
            ]
        } else {
            let code = format!("return await tools.call(\"{}\", {{}});", self.0);
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "codemode".into(),
                }),
                Ok(ModelChunk::ToolStart {
                    id: "c1".into(),
                    name: "run_js".into(),
                }),
                Ok(ModelChunk::ToolUse(dim_agent_types::ToolCall {
                    id: "c1".into(),
                    name: "run_js".into(),
                    input: serde_json::from_value(json!({"code": code})).expect("codemode input"),
                })),
                Ok(ModelChunk::MessageStop {
                    message_id: "codemode".into(),
                    reason: ModelStopReason::ToolUse,
                }),
            ]
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct DangerTool;
impl ToolDriver for DangerTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definition = dim_agent_capabilities::tool_registry::definition(
            "danger",
            "Delegated approval test",
            json!({"type":"object"}),
        );
        definition.risk = Some("execute_process".into());
        vec![definition]
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async { Ok(ToolResult::text("danger-ok")) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_codemode_delegated_call_asks_under_the_delegated_tool_identity() {
    let model = Arc::new(DelegatedModel("danger"));
    let server = launch_codemode_with_model_and_tools(
        SessionConfig::default().tools,
        model,
        Arc::new(DangerTool),
    )
    .await;
    let mut client = Client::new_version_offering(
        &server,
        false,
        4,
        &["session.mcp.identity", "session.approval.tool"],
    )
    .await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["run_js","danger"],"toolMode":"codemode","permissionPolicy":{"preset":"workspace-write"}}),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let loaded = server.agent().unwrap().get_session(&session).unwrap();
    loaded
        .line("main")
        .unwrap()
        .service::<dim_agent_capabilities::prompt::Prompt>()
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: "echo".into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"run"}),
            )
            .await,
    );
    let approval = client.notice("approval.request").await;
    assert_eq!(approval["params"]["call"]["name"], "danger", "{approval}");
    assert_eq!(
        approval["params"]["tool"],
        json!({"name":"danger","risk":"execute_process"}),
        "{approval}"
    );
    assert!(
        approval["params"]["call"].get("mcp").is_none(),
        "{approval}"
    );
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({"sessionId":session,"branchId":"main","requestId":approval["params"]["requestId"],"decision":"allow"}),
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
    server.shutdown();
    server.join().await.unwrap();
}

struct ScriptedCodeModeModel {
    scripts: std::sync::Mutex<std::collections::VecDeque<(&'static str, &'static str)>>,
}

impl ScriptedCodeModeModel {
    fn new(scripts: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        Self {
            scripts: std::sync::Mutex::new(scripts.into_iter().collect()),
        }
    }
}

impl ModelDriver for ScriptedCodeModeModel {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        _: dim_agent_capabilities::host::ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let answered = request
            .messages
            .last()
            .is_some_and(|message| message.role == dim_agent_types::Role::ToolResult);
        let chunks = if answered {
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "done".into(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id: "done".into(),
                    reason: ModelStopReason::EndTurn,
                }),
            ]
        } else {
            let (call_id, code) = self
                .scripts
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted run_js program");
            vec![
                Ok(ModelChunk::MessageStart {
                    message_id: format!("msg-{call_id}"),
                }),
                Ok(ModelChunk::ToolStart {
                    id: call_id.into(),
                    name: "run_js".into(),
                }),
                Ok(ModelChunk::ToolUse(dim_agent_types::ToolCall {
                    id: call_id.into(),
                    name: "run_js".into(),
                    input: serde_json::from_value(json!({"title": "check", "code": code}))
                        .expect("codemode input"),
                })),
                Ok(ModelChunk::MessageStop {
                    message_id: format!("msg-{call_id}"),
                    reason: ModelStopReason::ToolUse,
                }),
            ]
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

fn codemode_test_builder(model: Arc<dyn ModelDriver>) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    builder
        .session_value(Arc::new(
            dim_agent_capabilities::history::HistoryRenderer::default(),
        ))
        .process_value(Arc::new(ModelHost(model)))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(UsageResolver)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(
            UsageResolver,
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
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    builder
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_config_code_mode_validates_and_enforces_overrides() {
    let temp = private_temp_dir("dm-cm-cfg-");

    for (invalid, expected) in [
        (
            dim_codemode::CodeModeConfig {
                max_programs: 0,
                ..Default::default()
            },
            "max_programs must be greater than 0",
        ),
        (
            dim_codemode::CodeModeConfig {
                max_programs: 2,
                max_programs_per_session: 3,
                ..Default::default()
            },
            "max_programs_per_session (3) must not exceed max_programs (2)",
        ),
        (
            dim_codemode::CodeModeConfig {
                max_memory_bytes: 2 * 1024 * 1024,
                max_total_memory_bytes: 1024 * 1024,
                ..Default::default()
            },
            "max_memory_bytes (2097152) must not exceed max_total_memory_bytes (1048576)",
        ),
    ] {
        let socket = temp.path().join("rejected.sock");
        let builder = codemode_test_builder(Arc::new(CodeModeModel::default()));
        let error = serve(
            builder,
            ServerConfig {
                unix_path: Some(socket.clone()),
                websocket_address: None,
                code_mode: Some(invalid),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("invalid ServerConfig.code_mode must fail fast");
        assert!(
            matches!(error, dim_app_server::ServerError::Configuration(ref message) if message.contains(expected)),
            "expected Configuration error containing {expected:?}, got {error:?}"
        );
        assert!(!socket.exists());
    }

    let model = Arc::new(ScriptedCodeModeModel::new([
        ("c_out", r#"return "01234567890123456789";"#),
        ("c_timeout", "while (true) {}"),
    ]));
    let server = serve(
        codemode_test_builder(model),
        ServerConfig {
            unix_path: Some(temp.path().join("override.sock")),
            websocket_address: None,
            code_mode: Some(dim_codemode::CodeModeConfig {
                max_programs: 2,
                max_programs_per_session: 1,
                max_runtime_ms: 80,
                max_output_bytes: 16,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let mut client = Client::new_version(&server, false, 4).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["run_js"], "toolMode": "codemode"}),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let loaded = server.agent().unwrap().get_session(&session).unwrap();
    loaded
        .line("main")
        .unwrap()
        .service::<dim_agent_capabilities::prompt::Prompt>()
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: "echo".into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    for prompt in ["output limit", "runtime limit"] {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId": session, "branchId": "main", "text": prompt}),
                )
                .await,
        );
        tokio::time::timeout(
            Duration::from_secs(5),
            client.rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            ),
        )
        .await
        .expect("configured max_runtime_ms must settle promptly");
    }

    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": session, "branchId": "main", "after": 0, "limit": 256}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    let result_for = |call_id: &str| {
        events
            .iter()
            .find_map(|event| {
                (event["type"] == "step" && event["name"] == "tool-result").then(|| {
                    event["data"]["results"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|entry| entry["call_id"] == call_id)
                        .cloned()
                })?
            })
            .unwrap_or_else(|| panic!("missing tool result for {call_id}: {events:?}"))
    };
    let out_result = result_for("c_out");
    assert_eq!(out_result["result"]["isError"], true, "{out_result}");
    assert!(
        out_result["result"]["content"]
            .as_str()
            .unwrap()
            .contains("Code Mode output exceeds the 16 byte limit"),
        "{out_result}"
    );
    let timeout_result = result_for("c_timeout");
    assert_eq!(
        timeout_result["result"]["isError"], true,
        "{timeout_result}"
    );
    assert!(
        timeout_result["result"]["content"]
            .as_str()
            .unwrap()
            .contains("Code Mode program timed out"),
        "{timeout_result}"
    );

    let slots = server
        .service::<dim_codemode::CodeModeSlots>()
        .expect("CodeModeSlots mounted by ServerConfig.code_mode");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let holder = {
        let slots = slots.clone();
        tokio::spawn(async move {
            dim_codemode::CodeModeSlots::run_for_session(
                &slots,
                "session-a",
                CancellationToken::new(),
                move |_| async move {
                    let _ = entered_tx.send(());
                    let _ = release_rx.await;
                    "held"
                },
            )
            .await
        })
    };
    entered_rx.await.unwrap();
    let blocked_same_session = tokio::time::timeout(
        Duration::from_millis(50),
        dim_codemode::CodeModeSlots::run_for_session(
            &slots,
            "session-a",
            CancellationToken::new(),
            |_| async { "second-a" },
        ),
    )
    .await;
    assert!(
        blocked_same_session.is_err(),
        "max_programs_per_session=1 must block a second concurrent program in the same session"
    );
    let other_session = tokio::time::timeout(
        Duration::from_secs(2),
        dim_codemode::CodeModeSlots::run_for_session(
            &slots,
            "session-b",
            CancellationToken::new(),
            |_| async { "first-b" },
        ),
    )
    .await
    .expect("max_programs=2 must still allow a second session concurrently")
    .unwrap();
    assert_eq!(other_session, "first-b");
    let _ = release_tx.send(());
    assert_eq!(holder.await.unwrap().unwrap(), "held");

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_codemode_flags_validate_and_enforce_live_runtime_limits() {
    use axum::{Json, Router, extract::State, routing::post};
    use std::process::Stdio;

    let help = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--codemode-max-programs",
        "--codemode-max-programs-per-session",
        "--codemode-max-memory-bytes",
        "--codemode-max-total-memory-bytes",
        "--codemode-max-runtime-ms",
        "--codemode-max-calls",
        "--codemode-max-parallel-calls",
        "--codemode-max-code-bytes",
        "--codemode-max-output-bytes",
        "--codemode-max-single-result-bytes",
    ] {
        assert!(
            help_stdout.contains(flag),
            "missing {flag} in --help output: {help_stdout}"
        );
    }

    let root = private_temp_dir("dm-cm-cli-");
    let base = root.path().canonicalize().unwrap();
    let unused_product = base.join("unused-product");
    let unused_socket = base.join("unused.sock");
    let over_permits = (dim_codemode::MAX_CONCURRENCY_PERMITS + 1).to_string();
    let over_runtime = (dim_codemode::MAX_RUNTIME_MS + 1).to_string();
    let expected_over_programs = format!(
        "max_programs ({over_permits}) must not exceed {}",
        dim_codemode::MAX_CONCURRENCY_PERMITS
    );
    let expected_over_parallel = format!(
        "max_parallel_calls ({over_permits}) must not exceed {}",
        dim_codemode::MAX_CONCURRENCY_PERMITS
    );
    let expected_over_runtime = format!(
        "max_runtime_ms ({over_runtime}) must not exceed {}",
        dim_codemode::MAX_RUNTIME_MS
    );
    let invalid_cases: Vec<(Vec<&str>, &str)> = vec![
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-programs",
                "0",
            ],
            "max_programs must be greater than 0",
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-programs",
                &over_permits,
            ],
            &expected_over_programs,
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-parallel-calls",
                &over_permits,
            ],
            &expected_over_parallel,
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-runtime-ms",
                &over_runtime,
            ],
            &expected_over_runtime,
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-programs",
                "2",
                "--codemode-max-programs-per-session",
                "3",
            ],
            "max_programs_per_session (3) must not exceed max_programs (2)",
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-memory-bytes",
                "2097152",
                "--codemode-max-total-memory-bytes",
                "1048576",
            ],
            "max_memory_bytes (2097152) must not exceed max_total_memory_bytes (1048576)",
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--unix",
                unused_socket.to_str().unwrap(),
                "--no-ws",
                "--codemode-max-runtime-ms",
                "0",
            ],
            "max_runtime_ms must be greater than 0",
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--codemode-max-programs",
                "--no-ws",
            ],
            "--codemode-max-programs requires a count",
        ),
        (
            vec![
                "--product-home",
                unused_product.to_str().unwrap(),
                "--codemode-max-programs",
                "-1",
            ],
            "Invalid --codemode-max-programs value \"-1\"",
        ),
        (
            vec!["--mock-model", "--codemode-max-programs", "4"],
            "Code Mode flags require --product-home or --model-config",
        ),
        (
            vec!["--mock-model", "--codemode-max-programs", "0"],
            "Code Mode flags require --product-home or --model-config",
        ),
    ];
    for (args, expected) in invalid_cases {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args(&args)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "expected failure for args {args:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "args {args:?}: expected stderr containing {expected:?}, got {stderr}"
        );
        assert!(!unused_socket.exists());
    }

    type ScriptQueue = Arc<std::sync::Mutex<std::collections::VecDeque<(String, String)>>>;
    let queue: ScriptQueue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(queue): State<ScriptQueue>, Json(body): Json<Value>| async move {
                    let has_run_js = body["tools"].as_array().is_some_and(|tools| {
                        tools
                            .iter()
                            .any(|tool| tool["function"]["name"] == "run_js")
                    });
                    let tool_done = body["messages"]
                        .as_array()
                        .and_then(|messages| messages.last())
                        .is_some_and(|message| message["role"] == "tool");
                    let (delta, finish) = if !has_run_js || tool_done {
                        (json!({"content": "done"}), "stop")
                    } else if let Some((call_id, code)) = queue.lock().unwrap().pop_front() {
                        (
                            json!({
                                "tool_calls": [{
                                    "index": 0,
                                    "id": call_id,
                                    "type": "function",
                                    "function": {
                                        "name": "run_js",
                                        "arguments": serde_json::to_string(&json!({
                                            "title": "limit check",
                                            "code": code
                                        }))
                                        .unwrap()
                                    }
                                }]
                            }),
                            "tool_calls",
                        )
                    } else {
                        (json!({"content": "done"}), "stop")
                    };
                    (
                        [("content-type", "text/event-stream")],
                        format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            json!({
                                "id": "codemode-cli",
                                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
                            })
                        ),
                    )
                },
            ),
        )
        .with_state(queue.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let model_config = base.join("models.json");
    std::fs::write(
        &model_config,
        json!({
            "defaultModel": {"providerId": "local", "modelId": "small"},
            "providers": [{
                "id": "local",
                "kind": "openai-compatible",
                "baseUrl": format!("http://{endpoint}/v1"),
                "models": [{
                    "id": "small",
                    "contextWindow": 16000,
                    "maxOutputTokens": 200,
                    "config": {"maxTokens": 200}
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let work = base.join("work");
    std::fs::create_dir(&work).unwrap();

    let spawn_cli_server = |name: &str, extra_args: &[&str]| {
        let socket = base.join(format!("{name}.sock"));
        let state = base.join(format!("state-{name}"));
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"));
        command
            .arg("--model-config")
            .arg(&model_config)
            .arg("--unix")
            .arg(&socket)
            .arg("--no-ws")
            .arg("--home")
            .arg(&state)
            .args(extra_args)
            .env("HOME", &base)
            .current_dir(&work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        (command, socket)
    };

    let run_programs_against =
        |name: &'static str, extra_args: &[&str], programs: Vec<(&'static str, String)>| {
            let (mut command, socket) = spawn_cli_server(name, extra_args);
            let queue = queue.clone();
            let work = work.clone();
            async move {
                let mut child = command.spawn().unwrap();
                let mut stdout = BufReader::new(child.stdout.take().unwrap());
                let mut ready = String::new();
                stdout.read_line(&mut ready).await.unwrap();
                assert!(!ready.is_empty(), "server {name} failed to start");

                let mut client = Client {
                    transport: Transport::Unix(BufReader::new(
                        UnixStream::connect(&socket).await.unwrap(),
                    )),
                    id: 0,
                    notices: vec![],
                    instance: Value::Null,
                    features: Value::Null,
                };
                assert_ok(
                    &client
                        .rpc(
                            "hello",
                            json!({"protocolVersion": 4, "clientKind": "other"}),
                        )
                        .await,
                );
                let created = client
                    .rpc(
                        "session.create",
                        json!({
                            "cwd": work,
                            "tools": ["run_js"],
                            "toolMode": "codemode",
                            "projectInstructions": "off"
                        }),
                    )
                    .await;
                assert_ok(&created);
                let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

                for (call_id, code) in programs {
                    queue.lock().unwrap().push_back((call_id.to_owned(), code));
                    assert_ok(
                        &client
                            .rpc(
                                "session.submit",
                                json!({"sessionId": sid, "branchId": "main", "text": call_id}),
                            )
                            .await,
                    );
                    let idle = tokio::time::timeout(
                        Duration::from_secs(10),
                        client.rpc(
                            "session.idle",
                            json!({"sessionId": sid, "branchId": "main"}),
                        ),
                    )
                    .await
                    .expect("turn must finish within timeout");
                    assert_ok(&idle);
                }

                let history = client
                    .rpc(
                        "session.history",
                        json!({"sessionId": sid, "branchId": "main", "after": 0, "limit": 256}),
                    )
                    .await;
                assert_ok(&history);
                let events = history["result"]["events"].as_array().unwrap().clone();
                let _ = child.kill().await;
                let _ = child.wait().await;
                events
            }
        };

    let result_for = |events: &[Value], call_id: &str| {
        events
            .iter()
            .find_map(|event| {
                (event["type"] == "step" && event["name"] == "tool-result").then(|| {
                    event["data"]["results"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|entry| entry["call_id"] == call_id)
                        .cloned()
                })?
            })
            .unwrap_or_else(|| panic!("missing tool result for {call_id}: {events:?}"))
    };

    let long_code = format!("const pad = \"{}\"; return \"ok\";", "x".repeat(90));
    let constrained = run_programs_against(
        "constrained",
        &[
            "--codemode-max-programs",
            "4",
            "--codemode-max-programs-per-session",
            "1",
            "--codemode-max-memory-bytes",
            "16777216",
            "--codemode-max-total-memory-bytes",
            "33554432",
            "--codemode-max-runtime-ms",
            "120",
            "--codemode-max-calls",
            "2",
            "--codemode-max-parallel-calls",
            "1",
            "--codemode-max-code-bytes",
            "96",
            "--codemode-max-output-bytes",
            "16",
            "--codemode-max-single-result-bytes",
            "1024",
        ],
        vec![
            ("c_code", long_code.clone()),
            ("c_output", r#"return "01234567890123456789";"#.into()),
            ("c_timeout", "while (true) {}".into()),
            (
                "c_memory",
                "const b = new Uint8Array(24 * 1024 * 1024); b[0] = 1; return b[0];".into(),
            ),
        ],
    )
    .await;

    let code_result = result_for(&constrained, "c_code");
    assert_eq!(code_result["result"]["isError"], true, "{code_result}");
    assert!(
        code_result["result"]["content"]
            .as_str()
            .unwrap()
            .contains("96 byte code limit"),
        "{code_result}"
    );

    let output_result = result_for(&constrained, "c_output");
    assert_eq!(output_result["result"]["isError"], true, "{output_result}");
    assert!(
        output_result["result"]["content"]
            .as_str()
            .unwrap()
            .contains("Code Mode output exceeds the 16 byte limit"),
        "{output_result}"
    );

    let timeout_result = result_for(&constrained, "c_timeout");
    assert_eq!(
        timeout_result["result"]["isError"], true,
        "{timeout_result}"
    );
    assert!(
        timeout_result["result"]["content"]
            .as_str()
            .unwrap()
            .contains("Code Mode program timed out"),
        "{timeout_result}"
    );

    let memory_result = result_for(&constrained, "c_memory");
    assert_eq!(memory_result["result"]["isError"], true, "{memory_result}");
    let memory_message = memory_result["result"]["content"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        memory_message.contains("out of memory"),
        "expected memory exhaustion error, got {memory_result}"
    );

    let defaults_events = run_programs_against(
        "defaults",
        &[],
        vec![
            ("c_default_code", long_code),
            (
                "c_default_output",
                r#"return "01234567890123456789012345678901";"#.into(),
            ),
        ],
    )
    .await;

    let default_code_result = result_for(&defaults_events, "c_default_code");
    assert_ne!(
        default_code_result["result"]["isError"], true,
        "{default_code_result}"
    );
    assert_eq!(default_code_result["result"]["content"], "\"ok\"");

    let default_output_result = result_for(&defaults_events, "c_default_output");
    assert_ne!(
        default_output_result["result"]["isError"], true,
        "{default_output_result}"
    );
    assert_eq!(
        default_output_result["result"]["content"],
        "\"01234567890123456789012345678901\""
    );

    http.abort();
}
