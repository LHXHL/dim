use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    defaults::adapters::MockTools,
    history::HistoryRenderer,
    host::{HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream},
};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{AgentBuilder, AgentConfig, Session};
use dim_agent_types::{EventKind, ModelRequest, Role, ToolCall, TurnOutcome};
use dim_app_server::{RunningServer, ServerConfig, serve};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
use tokio_util::sync::CancellationToken;

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = PathBuf::from("/tmp").join(format!("dim-mode-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(directory.join("work")).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(directory.canonicalize().unwrap())
    }
    fn work(&self) -> PathBuf {
        self.0.join("work")
    }
    fn database(&self) -> PathBuf {
        self.0.join("dimcode.sqlite")
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn builder(codemode: bool) -> AgentBuilder {
    builder_with_model(codemode, None)
}

fn builder_with_model(codemode: bool, model: Option<Arc<dyn ModelDriver>>) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    if codemode {
        dim_codemode::install(&mut builder);
    }
    match model {
        Some(model) => {
            defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model)
        }
        None => defaults::mock_model_hosts(&mut builder),
    }
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    builder
}

struct HiddenCallModel;

impl ModelDriver for HiddenCallModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let answered = request
            .messages
            .iter()
            .any(|message| message.role == Role::ToolResult);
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
                    message_id: "hidden".into(),
                }),
                Ok(ModelChunk::ToolStart {
                    id: "h1".into(),
                    name: "echo".into(),
                }),
                Ok(ModelChunk::ToolUse(ToolCall {
                    id: "h1".into(),
                    name: "echo".into(),
                    input: serde_json::from_value(json!({"text": "hi"})).expect("echo input"),
                })),
                Ok(ModelChunk::ToolStart {
                    id: "h2".into(),
                    name: "codemod".into(),
                }),
                Ok(ModelChunk::ToolUse(ToolCall {
                    id: "h2".into(),
                    name: "codemod".into(),
                    input: Default::default(),
                })),
                Ok(ModelChunk::MessageStop {
                    message_id: "hidden".into(),
                    reason: ModelStopReason::ToolUse,
                }),
            ]
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

struct ScriptedModel {
    scripts: Vec<Vec<(String, serde_json::Value)>>,
    requests: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
}

impl ScriptedModel {
    fn calls(calls: Vec<Vec<&str>>) -> Self {
        Self {
            scripts: calls
                .into_iter()
                .map(|batch| {
                    batch
                        .into_iter()
                        .map(|name| {
                            let input = if name == "echo" {
                                json!({"text": "hi"})
                            } else {
                                json!({})
                            };
                            (name.to_owned(), input)
                        })
                        .collect()
                })
                .collect(),
            requests: Default::default(),
        }
    }
}

impl ModelDriver for ScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let round = {
            let mut requests = self.requests.lock().unwrap();
            let round = requests.len();
            requests.push(request);
            round
        };
        let chunks = match self.scripts.get(round) {
            Some(batch) if !batch.is_empty() => {
                let mut chunks = vec![Ok(ModelChunk::MessageStart {
                    message_id: "calls".into(),
                })];
                for (index, (name, input)) in batch.iter().enumerate() {
                    let id = format!("c{round}-{index}");
                    chunks.push(Ok(ModelChunk::ToolStart {
                        id: id.clone(),
                        name: name.clone(),
                    }));
                    chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                        id,
                        name: name.clone(),
                        input: serde_json::from_value(input.clone()).unwrap_or_default(),
                    })));
                }
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id: "calls".into(),
                    reason: ModelStopReason::ToolUse,
                }));
                chunks
            }
            _ => vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "end".into(),
                }),
                Ok(ModelChunk::Text("done".into())),
                Ok(ModelChunk::TextEnd),
                Ok(ModelChunk::MessageStop {
                    message_id: "end".into(),
                    reason: ModelStopReason::EndTurn,
                }),
            ],
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codemode_preserves_the_session_file_and_routes_its_image_like_read() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use dim_agent_capabilities::{
        host::SessionFiles,
        workspace_tools::{self, WorkspaceToolsConfig},
    };
    use dim_agent_runtime::{SessionConfig, SessionLines};
    use dim_agent_types::{
        ImageSourceType, InputMode, MessageContent, MessagePart, ModelCapabilities,
        ModelCapabilitySnapshot, ToolContent, ToolContentBlock, ToolMode,
    };
    use sha2::{Digest, Sha256};

    let home = Home::new();
    let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\
        \x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
    std::fs::write(home.work().join("pixel.gif"), gif).unwrap();
    let reference = format!("img:{}", &format!("{:x}", Sha256::digest(gif))[..16]);
    let cases = [
        (true, ToolMode::Normal, false),
        (true, ToolMode::Codemode, false),
        (true, ToolMode::Codemode, true),
        (false, ToolMode::Normal, false),
        (false, ToolMode::Codemode, false),
        (false, ToolMode::Codemode, true),
    ];
    let read = json!({"path": "pixel.gif"});
    let direct_code = format!("return (await tools.call('read', {read})).content;");
    let composite_code = format!(
        "const img = await tools.call('read', {read}); return {{note: 'captured', screen: img}};"
    );
    let model = Arc::new(ScriptedModel {
        scripts: cases
            .into_iter()
            .flat_map(|(_, mode, composite)| {
                let call = if mode == ToolMode::Normal {
                    ("read".into(), read.clone())
                } else if composite {
                    ("run_js".into(), json!({"code": composite_code}))
                } else {
                    ("run_js".into(), json!({"code": direct_code}))
                };
                [vec![call], vec![]]
            })
            .collect(),
        requests: Default::default(),
    });
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    workspace_tools::install(
        &mut builder,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.0.join("command-output"),
        },
    );
    dim_codemode::install(&mut builder);
    let server = launch_with(&home, builder).await;
    let files = server.service::<SessionFiles>().unwrap();
    for (vision, mode, composite) in cases {
        let mut config = SessionConfig {
            cwd: home.work().to_str().unwrap().into(),
            tools: Some(vec!["run_js".into(), "read".into()]),
            tool_mode: mode,
            ..Default::default()
        };
        config.model.capability_snapshot = Some(ModelCapabilitySnapshot {
            target: AgentConfig::default().model,
            capabilities: ModelCapabilities {
                vision,
                ..ModelCapabilities::with_limits(128_000, 16_384)
            },
            reasoning: None,
            service_tier: None,
        });
        let session = server
            .agent()
            .unwrap()
            .create_session(config, Default::default())
            .await
            .unwrap();
        session
            .submit("read".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), session.idle("main"))
            .await
            .unwrap()
            .unwrap();
        let events = chain_events(&session, "main", ..).await.unwrap();
        let result = |parent: Option<&str>| {
            events
                .iter()
                .find_map(|event| match &event.kind {
                    EventKind::ToolResult(batch) if event.parent_call_id.as_deref() == parent => {
                        batch.results.first()
                    }
                    _ => None,
                })
                .expect("the read result was recorded")
        };
        let outer = result(None);
        let ToolContent::Blocks(blocks) = &outer.result.content else {
            panic!("{:?}", outer.result)
        };
        let ToolContentBlock::Image { source } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(source.source_type, ImageSourceType::File);
        assert_eq!(source.media_type, "image/gif");
        assert!(source.data.is_none());
        if mode == ToolMode::Codemode {
            let child = result(Some(&outer.call_id));
            if composite {
                assert!(blocks[0].text().unwrap().contains("\"note\":\"captured\""));
                assert!(blocks[0].text().unwrap().contains("\"screen\""));
                assert_eq!(blocks[2].text(), Some("]}}"));
            } else {
                assert_eq!(child.result.content, outer.result.content);
            }
        }
        let bytes = AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files)
            .read(
                session.id().into(),
                source.file_id.clone().unwrap(),
                0,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(bytes, gif);
        // The driver sees the routed request after the timeline records the file reference.
        let request = model.requests.lock().unwrap().last().unwrap().clone();
        let delivered = request
            .messages
            .iter()
            .find_map(|message| {
                let MessageContent::Parts(parts) = &message.content else {
                    return None;
                };
                parts.iter().find_map(|part| match part {
                    MessagePart::ToolResult {
                        tool_use_id,
                        content: ToolContent::Blocks(blocks),
                        ..
                    } if tool_use_id == &outer.call_id => Some(blocks),
                    _ => None,
                })
            })
            .unwrap();
        if vision {
            let ToolContentBlock::Image { source } = &delivered[1] else {
                panic!("{delivered:?}")
            };
            assert_eq!(STANDARD.decode(source.data.as_ref().unwrap()).unwrap(), gif);
        } else {
            assert!(delivered.iter().all(|block| block.text().is_some()));
            assert_eq!(delivered[1].text(), Some(reference.as_str()));
        }
        session.close().await.unwrap();
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn scripted_turn(
    server: &RunningServer,
    client: &mut Client,
    home: &Home,
    tools: Value,
) -> Vec<Arc<dim_agent_types::AgentEvent>> {
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home.work(), "tools": tools}),
        )
        .await;
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    chain_events(&live_session(server, &session), "main", ..)
        .await
        .unwrap()
}

fn error_results(events: &[Arc<dim_agent_types::AgentEvent>]) -> Vec<String> {
    events
        .iter()
        .flat_map(|event| match &event.kind {
            EventKind::ToolResult(batch) => batch
                .results
                .iter()
                .filter(|entry| entry.result.is_error == Some(true))
                .map(|entry| serde_json::to_string(&entry.result.content).unwrap())
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

fn turn_outcome(events: &[Arc<dim_agent_types::AgentEvent>]) -> String {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(format!("{:?}", data.outcome)),
            _ => None,
        })
        .unwrap_or_else(|| "no turn end".into())
}

async fn launch_scripted(home: &Home, model: ScriptedModel) -> RunningServer {
    launch_with(home, builder_with_model(false, Some(Arc::new(model)))).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_to_a_tool_not_offered_gets_an_error_result_and_the_turn_continues() {
    for (name, expect) in [
        (
            "totally_invented_tool",
            vec!["Unknown tool: totally_invented_tool"],
        ),
        (
            "miscopied_h0123456789ab",
            vec!["Unknown tool: miscopied_h0123456789ab"],
        ),
        (
            "wrong_echo",
            vec!["Unknown tool: wrong_echo", "Did you mean echo"],
        ),
    ] {
        let home = Home::new();
        let server = launch_scripted(&home, ScriptedModel::calls(vec![vec![name]])).await;
        let mut client = Client::connect(&server).await;
        let events = scripted_turn(&server, &mut client, &home, json!(["echo"])).await;
        let errors = error_results(&events);
        assert_eq!(errors.len(), 1, "{name}: {events:?}");
        for needle in expect {
            assert!(errors[0].contains(needle), "{name}: {errors:?}");
        }
        let outcome = turn_outcome(&events);
        assert!(outcome.starts_with("Completed"), "{name}: {outcome}");
        let calls = events
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::ModelCall(_)))
            .count();
        assert!(calls >= 2, "{name}: the model is asked again: {events:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_unoffered_call_recovers_without_failing_the_turn() {
    let home = Home::new();
    let server = launch_scripted(
        &home,
        ScriptedModel::calls(vec![
            vec!["invented_one"],
            vec!["invented_two"],
            vec!["invented_three"],
            vec!["invented_four"],
        ]),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let events = scripted_turn(&server, &mut client, &home, json!([])).await;
    let errors = error_results(&events);
    for round in ["one", "two", "three", "four"] {
        assert!(
            errors
                .iter()
                .any(|text| text.contains(&format!("Unknown tool: invented_{round}"))),
            "{round}: {errors:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.kind,
                EventKind::ToolCall(batch)
                    if batch.calls.iter().any(|call| call.name == format!("invented_{round}"))
            )),
            "the {round} batch committed: {events:?}"
        );
    }
    assert_eq!(errors.len(), 4, "{errors:?}");
    let outcome = turn_outcome(&events);
    assert!(outcome.starts_with("Completed"), "{outcome}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mixed_batch_settles_valid_calls_and_unoffered_errors() {
    let home = Home::new();
    let server = launch_scripted(&home, ScriptedModel::calls(vec![vec!["echo", "invented"]])).await;
    let mut client = Client::connect(&server).await;
    let events = scripted_turn(&server, &mut client, &home, json!(["echo"])).await;
    let batch = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(batch) => Some(batch),
            _ => None,
        })
        .expect("one committed batch");
    assert_eq!(batch.results.len(), 2, "both calls settle: {batch:?}");
    let settled: Vec<(bool, String)> = batch
        .results
        .iter()
        .map(|entry| {
            (
                entry.result.is_error == Some(true),
                serde_json::to_string(&entry.result.content).unwrap(),
            )
        })
        .collect();
    assert!(
        settled.iter().any(|(error, _)| !error),
        "the valid call settles normally: {settled:?}"
    );
    assert!(
        settled
            .iter()
            .any(|(error, text)| *error && text.contains("Unknown tool: invented")),
        "the unoffered call settles as an error: {settled:?}"
    );
    let outcome = turn_outcome(&events);
    assert!(outcome.starts_with("Completed"), "{outcome}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_to_the_former_minted_name_recovers_as_unoffered() {
    let legacy = dim_agent_capabilities::tool_registry::mcp_names::legacy("docs", "lookup/item");
    let scripted = |rounds: &[&str]| ScriptedModel {
        scripts: rounds
            .iter()
            .map(|name| vec![(name.to_string(), serde_json::json!({}))])
            .collect(),
        requests: Default::default(),
    };
    let home = Home::new();
    let server = launch_scripted(&home, scripted(&[&legacy, "x2", "x3", "x4"])).await;
    let mut client = Client::connect(&server).await;
    let events = scripted_turn(&server, &mut client, &home, json!([])).await;
    let errors = error_results(&events);
    for name in [legacy.as_str(), "x2", "x3", "x4"] {
        assert!(
            errors
                .iter()
                .any(|text| text.contains(&format!("Unknown tool: {name}"))),
            "the former spelling settles as an error result: {errors:?}"
        );
    }
    assert_eq!(errors.len(), 4, "{errors:?}");
    let outcome = turn_outcome(&events);
    assert!(outcome.starts_with("Completed"), "{outcome}");
}

async fn launch_with(home: &Home, builder: AgentBuilder) -> RunningServer {
    serve(builder, config(home)).await.unwrap()
}

fn config(home: &Home) -> ServerConfig {
    let models = AimuxModels::from_config(
        serde_json::from_value::<ModelConfigFile>(json!({
            "defaultModel": {"providerId": "local", "modelId": "scripted"},
            "providers": [{"id": "local", "kind": "openai-compatible", "baseUrl": "http://127.0.0.1:1/v1", "models": [{"id": "scripted", "contextWindow": 128000, "maxOutputTokens": 4096, "config": {"maxTokens": 64}}]}]
        }))
        .unwrap(),
    )
    .unwrap();
    ServerConfig {
        unix_path: Some(home.0.join("server.sock")),
        websocket_address: None,
        target_home: Some(home.0.clone()),
        model_catalog: Some(Arc::new(models)),
        ..Default::default()
    }
}

async fn launch(home: &Home, codemode: bool) -> RunningServer {
    launch_with(home, builder(codemode)).await
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
}
impl Client {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
        };
        client
            .rpc(
                "hello",
                json!({"protocolVersion": 4, "clientKind": "other"}),
            )
            .await;
        client
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        self.stream
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let stream = &mut self.stream;
        tokio::time::timeout(Duration::from_secs(30), async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"].as_u64() == Some(request["id"].as_u64().unwrap()) {
                    return value;
                }
            }
        })
        .await
        .expect("response deadline")
    }
    async fn create(&mut self, home: &Home, extra: Value) -> String {
        let mut params = json!({"cwd": home.work(), "tools": []});
        for (key, value) in extra.as_object().unwrap() {
            params[key] = value.clone();
        }
        let created = self.rpc("session.create", params).await;
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    }
    async fn get(&mut self, session: &str) -> Value {
        self.rpc("session.tool_mode.get", json!({"sessionId": session}))
            .await
    }
    async fn update(&mut self, session: &str, mode: &str) -> Value {
        self.rpc(
            "session.tool_mode.update",
            json!({"sessionId": session, "mode": mode}),
        )
        .await
    }
}

fn live_session(server: &RunningServer, id: &str) -> Session {
    server.agent().unwrap().get_session(id).unwrap()
}

async fn last_request(session: &Session) -> Arc<ModelRequest> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(data) => Some(data.request.clone()),
            _ => None,
        })
        .next_back()
        .expect("a model request")
}

fn stored_config(home: &Home, session: &str) -> String {
    let connection = rusqlite::Connection::open(home.database()).unwrap();
    connection
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id = ?1",
            [session],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_session_starts_normal_and_falls_back_when_the_entry_tool_is_absent() {
    let home = Home::new();
    let server = launch(&home, false).await;
    let mut client = Client::connect(&server).await;
    let session = client.create(&home, json!({})).await;

    let read = client.get(&session).await;
    assert_eq!(read["result"]["mode"], "normal", "{read}");
    assert_eq!(read["result"]["effective"], "normal", "{read}");

    let updated = client.update(&session, "shell").await;
    assert_eq!(updated["result"]["mode"], "shell", "{updated}");
    assert_eq!(
        updated["result"]["effective"], "normal",
        "the assembly mounts no execute, so shell is not in force: {updated}"
    );
    let read = client.get(&session).await;
    assert_eq!(read["result"]["mode"], "shell", "{read}");
    assert_eq!(read["result"]["effective"], "normal", "{read}");
    assert!(
        stored_config(&home, &session).contains("\"toolMode\":\"shell\""),
        "the record carries the choice"
    );

    let updated = client.update(&session, "normal").await;
    assert_eq!(updated["result"]["mode"], "normal", "{updated}");
    assert_eq!(updated["result"]["effective"], "normal", "{updated}");
    assert!(
        !stored_config(&home, &session).contains("toolMode"),
        "normal is omitted from the record"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_records_the_operators_choice() {
    let home = Home::new();
    let server = launch(&home, false).await;
    let mut client = Client::connect(&server).await;
    let session = client.create(&home, json!({"toolMode": "codemode"})).await;

    let read = client.get(&session).await;
    assert_eq!(read["result"]["mode"], "codemode", "{read}");
    assert_eq!(
        read["result"]["effective"], "normal",
        "the assembly mounts no codemode, so the chosen mode is not in force: {read}"
    );
    assert!(
        stored_config(&home, &session).contains("\"toolMode\":\"codemode\""),
        "the record carries the creation choice"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chosen_mode_without_its_entry_tool_declares_the_normal_surface() {
    let home = Home::new();
    let server = launch(&home, false).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home.work(), "toolMode": "codemode"}),
        )
        .await;
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let request = last_request(&live_session(&server, &session)).await;
    let names = request
        .tools
        .as_ref()
        .expect("a normal request declares tools")
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    assert!(
        !names.is_empty(),
        "the normal surface is not empty: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "run_js"),
        "normal hides the entry tool: {names:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codemode_declares_only_its_entry_and_skill() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home.work(), "toolMode": "codemode", "tools": ["run_js", "skill"]}),
        )
        .await;
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let mode = client.get(&session).await;
    assert_eq!(mode["result"]["effective"], "codemode", "{mode}");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let request = last_request(&live_session(&server, &session)).await;
    let mut names = request
        .tools
        .as_ref()
        .expect("a codemode request declares tools")
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["run_js"], "{names:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codemode_description_names_the_only_top_level_entry_and_computed_aggregates() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let session = client
        .create(
            &home,
            json!({"toolMode": "codemode", "tools": ["run_js", "echo", "write"]}),
        )
        .await;
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let request = last_request(&live_session(&server, &session)).await;
    let tools = request
        .tools
        .as_ref()
        .expect("a Code Mode request declares tools");
    let mut names = tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        ["run_js"],
        "the top level offers only the entry tool: {names:?}"
    );
    let system = serde_json::to_string(request.system.as_ref().unwrap()).unwrap();
    assert!(system.contains("`recall`, if available"));
    let description = &tools[0].description;
    for rule in [
        "All tools are discovered and called through `run_js`.",
        "Write `code` as a JSON string value",
        "is read again by JavaScript string or template literal",
        "search may miss tools whose wording differs",
        "inspect parameters with `tools.schema`, then call them with `tools.call`",
        "tools.search(query, { type?, cursor? })",
        "tools.list({ type?, cursor? })",
        "tools.schema(name | names[])",
        "tools.call(name, args)",
        "return (await tools.call(name, args)).content",
        "compute the result in JavaScript",
        "named object whose fields keep each value with its source",
        "do not return a positional array of raw child results",
    ] {
        assert!(
            description.contains(rule),
            "{rule:?} missing from the codemode description:\n{description}"
        );
    }
    assert!(
        !description.contains("Only the request's tools are callable"),
        "the ambiguous top-level sentence is gone:\n{description}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_level_call_outside_the_mode_is_refused() {
    let home = Home::new();
    let server = launch_with(
        &home,
        builder_with_model(true, Some(Arc::new(HiddenCallModel))),
    )
    .await;
    let mut client = Client::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home.work(), "toolMode": "codemode", "tools": ["run_js", "echo"]}),
        )
        .await;
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");
    let events = chain_events(&live_session(&server, &session), "main", ..)
        .await
        .unwrap();
    let errors = error_results(&events);
    assert_eq!(errors.len(), 2, "{errors:?}");
    for name in ["echo", "codemod"] {
        let expected = format!("Unknown tool: {name}. Available tools: run_js");
        assert!(
            errors.contains(&serde_json::to_string(&expected).unwrap()),
            "{errors:?}"
        );
    }
    let completed = events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::TurnEnd(data)
                if matches!(&data.outcome, TurnOutcome::Completed { .. })
        )
    });
    assert!(completed, "the turn completes: {events:?}");
    let calls = events
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::ModelCall(_)))
        .count();
    assert!(
        calls >= 2,
        "the model is asked again in the same turn: {events:?}"
    );
}
