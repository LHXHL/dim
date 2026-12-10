use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    adapters::MockTools,
    defaults,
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
    rounds: std::sync::atomic::AtomicUsize,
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
            rounds: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ModelDriver for ScriptedModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let round = self
            .rounds
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
async fn the_third_unoffered_call_recovers_and_the_fourth_fails_the_turn() {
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
    for round in ["one", "two", "three"] {
        assert!(
            errors
                .iter()
                .any(|text| text.contains(&format!("Unknown tool: invented_{round}"))),
            "{round}: {errors:?}"
        );
    }
    let unexecuted = errors
        .iter()
        .filter(|text| text.contains("Tool was not executed"))
        .count();
    assert_eq!(unexecuted, 1, "{errors:?}");
    assert_eq!(errors.len(), 4, "{errors:?}");
    let outcome = turn_outcome(&events);
    assert!(
        outcome.contains("Too many calls to tools that were not offered"),
        "{outcome}"
    );
    assert!(
        events.iter().all(|event| !matches!(
            &event.kind,
            EventKind::ToolCall(batch) if batch.calls.iter().any(|call| call.name == "invented_four")
        )),
        "the fourth batch never committed: {events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mixed_batch_settles_valid_calls_and_counts_only_unoffered() {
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
    let legacy = dim_agent_capabilities::mcp_names::legacy("docs", "lookup/item");
    let scripted = |rounds: &[&str]| ScriptedModel {
        scripts: rounds
            .iter()
            .map(|name| vec![(name.to_string(), serde_json::json!({}))])
            .collect(),
        rounds: std::sync::atomic::AtomicUsize::new(0),
    };
    let home = Home::new();
    let server = launch_scripted(&home, scripted(&[&legacy, "x2", "x3", "x4"])).await;
    let mut client = Client::connect(&server).await;
    let events = scripted_turn(&server, &mut client, &home, json!([])).await;
    let errors = error_results(&events);
    assert!(
        errors
            .iter()
            .any(|text| text.contains(&format!("Unknown tool: {legacy}"))),
        "the former spelling settles as an error result: {errors:?}"
    );
    for round in ["x2", "x3"] {
        assert!(
            errors
                .iter()
                .any(|text| text.contains(&format!("Unknown tool: {round}"))),
            "{round}: {errors:?}"
        );
    }
    assert_eq!(
        errors
            .iter()
            .filter(|text| text.contains("Tool was not executed"))
            .count(),
        1,
        "the fourth batch never commits: {errors:?}"
    );
    let outcome = turn_outcome(&events);
    assert!(
        outcome.contains("Too many calls to tools that were not offered"),
        "the former spelling counted toward the budget: {outcome}"
    );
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
        !names.iter().any(|name| name == "codemode"),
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
            json!({"cwd": home.work(), "toolMode": "codemode", "tools": ["codemode", "skill"]}),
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
    assert_eq!(names, ["codemode"], "{names:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codemode_description_names_the_only_top_level_entry_and_computed_aggregates() {
    let home = Home::new();
    let server = launch(&home, true).await;
    let mut client = Client::connect(&server).await;
    let session = client
        .create(
            &home,
            json!({"toolMode": "codemode", "tools": ["codemode", "echo", "write"]}),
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
        .expect("a codemode request declares tools");
    let mut names = tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        ["codemode"],
        "the top level offers only the entry tool: {names:?}"
    );
    let description = &tools[0].description;
    for rule in [
        "This request declares only `codemode` at the top level",
        "plus `skill` when that tool is available",
        "call it inside the program with tools.call(name, args)",
        "fails with `Unknown tool`",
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
            json!({"cwd": home.work(), "toolMode": "codemode", "tools": ["codemode", "echo"]}),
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
    let refused = events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::ToolResult(batch)
                if batch.results.iter().any(|entry|
                    entry.result.is_error == Some(true)
                        && serde_json::to_string(&entry.result.content).unwrap().contains("Unknown tool: echo")
                )
        )
    });
    assert!(refused, "the top-level echo call is refused: {events:?}");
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
