use super::*;
use dim_agent_capabilities::{
    adapters::DefaultPrepareModelPlugin,
    history::HistoryRenderer,
    host::{
        CompactionStrategyHost, ContextModelHost, HostError, IdentityContext, ModelChunk,
        ModelConnection, ModelDriver, ModelHost, ModelStopReason, ModelStream, PrepareContextHost,
    },
};
use dim_agent_runtime::{SessionLines, testing::chain_events};
use dim_agent_types::{
    InputMessageData, MessagePart, ModelRequest, ProviderResponseOutput, ProviderToolOutput, Role,
    SourceReference,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn record(items: Vec<serde_json::Map<String, Value>>) -> ProviderResponseOutput {
    ProviderResponseOutput {
        model_id: "deepseek-flash".into(),
        endpoint: "https://api.deepseek.com/responses".into(),
        items,
    }
}

fn item(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().cloned().expect("an object item")
}

fn start(id: &str) -> Result<ModelChunk, HostError> {
    Ok(ModelChunk::MessageStart {
        message_id: id.into(),
    })
}

fn text(parts: Vec<MessagePart>) -> Result<ModelChunk, HostError> {
    Ok(ModelChunk::Content(parts))
}

fn stop(id: &str) -> Result<ModelChunk, HostError> {
    Ok(ModelChunk::MessageStop {
        message_id: id.into(),
        reason: ModelStopReason::EndTurn,
    })
}

fn text_part(value: &str) -> MessagePart {
    MessagePart::Text {
        provider_metadata: None,
        text: value.into(),
        start_time: None,
        end_time: None,
    }
}

struct SearchModel {
    requests: Arc<std::sync::Mutex<Vec<Arc<ModelRequest>>>>,
}

impl ModelDriver for SearchModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let index = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len() - 1
            };
            let mut chunks = vec![start("message")];
            if index == 0 {
                let search = item(json!({
                    "type": "web_search_call",
                    "id": "s1",
                    "status": "completed",
                    "action": {"type": "search", "query": "查询"}
                }));
                chunks.push(Ok(ModelChunk::ProviderTool(ProviderToolOutput {
                    call_id: "s1".into(),
                    name: "deepseek_web_search".into(),
                    input: item(json!({"type": "search", "query": "查询"})),
                    output: item(json!({"status": "completed"})),
                    is_error: false,
                })));
                chunks.push(Ok(ModelChunk::Source(SourceReference {
                    id: "deepseek-1-0-0".into(),
                    url: "https://例子.测试/路径".into(),
                    title: Some("标题".into()),
                    provider_metadata: Some(item(json!({
                        "deepseek": {
                            "itemId": "m1",
                            "outputIndex": 1,
                            "contentIndex": 0,
                            "annotationIndex": 0,
                            "startIndex": 0,
                            "endIndex": 2,
                            "offsetUnit": "unicode-code-point"
                        }
                    }))),
                })));
                chunks.push(Ok(ModelChunk::ProviderResponse(record(vec![
                    item(json!({
                        "type": "reasoning",
                        "id": "r1",
                        "summary": [],
                        "content": [{"type": "reasoning_text", "text": "分析"}],
                        "signature": "sig-中文"
                    })),
                    item(json!({
                        "type": "message",
                        "id": "m1",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "答案"}]
                    })),
                    search,
                ]))));
                chunks.push(Ok(ModelChunk::Text("答案".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(text(vec![text_part("答案")]));
            } else {
                chunks.push(Ok(ModelChunk::ProviderResponse(record(vec![]))));
                chunks.push(Ok(ModelChunk::Text("第二".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(text(vec![text_part("第二")]));
            }
            chunks.push(stop("message"));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct GateModel {
    requests: Arc<std::sync::Mutex<Vec<Arc<ModelRequest>>>>,
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
    tool_turn: bool,
}

impl ModelDriver for GateModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let index = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len() - 1
            };
            if index == 0 {
                self.entered.add_permits(1);
                let permit = self.release.acquire().await.expect("the gate stays open");
                permit.forget();
            }
            let chunks = if self.tool_turn && index == 0 {
                vec![
                    start("message"),
                    Ok(ModelChunk::ToolStart {
                        id: "call-1".into(),
                        name: "echo".into(),
                    }),
                    Ok(ModelChunk::ToolUse(dim_agent_types::ToolCall {
                        id: "call-1".into(),
                        name: "echo".into(),
                        input: serde_json::Map::new(),
                    })),
                    Ok(ModelChunk::MessageStop {
                        message_id: "message".into(),
                        reason: ModelStopReason::ToolUse,
                    }),
                ]
            } else {
                vec![
                    start("message"),
                    Ok(ModelChunk::Text("done".into())),
                    Ok(ModelChunk::TextEnd),
                    text(vec![text_part("done")]),
                    stop("message"),
                ]
            };
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct CountingTools(Arc<AtomicUsize>);

impl ToolDriver for CountingTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            serde_json::from_value(json!({
                "name": "echo",
                "description": "",
                "inputSchema": {},
                "source": "static"
            }))
            .unwrap(),
        ]
    }

    fn execute(
        &self,
        _: dim_agent_types::ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, dim_agent_types::ToolResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(dim_agent_types::ToolResult::text("ok")) })
    }
}

fn session_builder(model: Arc<dyn ModelDriver>, tools: Arc<dyn ToolDriver>) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model)))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    defaults::tool_host(&mut builder, tools);
    builder
}

async fn server_with(model: Arc<dyn ModelDriver>, tools: Arc<dyn ToolDriver>) -> RunningServer {
    let socket =
        std::path::PathBuf::from("/tmp").join(format!("dim-search-{}/s", uuid::Uuid::new_v4()));
    serve(
        session_builder(model, tools),
        ServerConfig {
            unix_path: Some(socket),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn client_with(server: &RunningServer, features: &[&str]) -> Client {
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(server.unix_path.as_ref().unwrap())
                .await
                .unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    let hello = json!({
        "protocolVersion": 4,
        "clientKind": "other",
        "features": features
    });
    let result = client.rpc("hello", hello).await;
    assert_ok(&result);
    client.instance = result["result"]["instanceId"].clone();
    client.features = result["result"]["features"].clone();
    client
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "the strict decode is the assertion")]
struct LegacyInputMessage {
    #[serde(default)]
    submission_id: Option<String>,
    #[serde(default)]
    user: Option<dim_agent_types::UserInput>,
    #[serde(default)]
    blocks: Vec<dim_agent_types::InputBlock>,
    #[serde(default)]
    mode: Option<dim_agent_types::InputMode>,
    #[serde(default)]
    handover: Option<dim_agent_types::InputHandover>,
}

fn assert_legacy_input(event: &Value) {
    assert_eq!(event["type"], "input");
    assert_eq!(event["name"], "message");
    assert!(
        event["data"].get("web_search").is_none(),
        "an undeclared connection must not see web_search: {event}"
    );
    serde_json::from_value::<LegacyInputMessage>(event["data"].clone())
        .expect("an old strict decoder accepts the projected input");
}

async fn notice_input(client: &mut Client, submission: &str) -> Value {
    loop {
        let notice = client.notice("session.event").await;
        let event = notice["params"]["event"].clone();
        if event["type"] == "input"
            && event["name"] == "message"
            && event["data"]["submission_id"] == submission
        {
            return event;
        }
    }
}

fn input_event<'a>(events: &'a [Value], submission: &str) -> &'a Value {
    events
        .iter()
        .find(|event| {
            event["type"] == "input"
                && event["name"] == "message"
                && event["data"]["submission_id"] == submission
        })
        .expect("the input event is projected")
}

#[tokio::test]
async fn the_switch_is_negotiated_across_every_outlet_and_provider_output_persists() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let executed = Arc::new(AtomicUsize::new(0));
    let server = server_with(
        Arc::new(SearchModel {
            requests: requests.clone(),
        }),
        Arc::new(CountingTools(executed.clone())),
    )
    .await;
    let mut declared = client_with(&server, &[dim_agent_types::WEB_SEARCH_FEATURE]).await;
    let mut legacy = client_with(&server, &[]).await;

    let created = declared
        .rpc("session.create", json!({"cwd":std::env::temp_dir(),"tools":["echo"],"permissionPolicy":{"preset":"full-access"}}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &declared
            .rpc("session.attach", json!({"sessionId":id}))
            .await,
    );
    assert_ok(&legacy.rpc("session.attach", json!({"sessionId":id})).await);

    let submission = uuid::Uuid::new_v4().to_string();
    let submitted = declared
        .rpc(
            "session.submit",
            json!({"sessionId":id,"submissionId":submission,"text":"hello","webSearch":true}),
        )
        .await;
    assert_ok(&submitted);
    assert_eq!(submitted["result"]["event"]["data"]["web_search"], true);

    let resubmitted = legacy
        .rpc(
            "session.submit",
            json!({"sessionId":id,"submissionId":submission,"text":"hello"}),
        )
        .await;
    assert_ok(&resubmitted);
    assert_legacy_input(&resubmitted["result"]["event"]);

    let looked_up = legacy
        .rpc(
            "session.input_lookup",
            json!({"sessionId":id,"branchId":"main","submissionId":submission}),
        )
        .await;
    assert_ok(&looked_up);
    assert_legacy_input(&looked_up["result"]["event"]);

    let session = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the session is loaded");
    session.idle("main").await.unwrap();

    let live_legacy = notice_input(&mut legacy, &submission).await;
    assert_legacy_input(&live_legacy);
    let live_declared = notice_input(&mut declared, &submission).await;
    assert_eq!(live_declared["data"]["web_search"], true);

    let legacy_history = legacy
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":64}),
        )
        .await;
    assert_ok(&legacy_history);
    assert_legacy_input(input_event(
        legacy_history["result"]["events"].as_array().unwrap(),
        &submission,
    ));
    let declared_history = declared
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":64}),
        )
        .await;
    assert_ok(&declared_history);
    let declared_events = declared_history["result"]["events"].as_array().unwrap();
    assert_eq!(
        input_event(declared_events, &submission)["data"]["web_search"],
        true
    );
    assert!(
        declared_events
            .iter()
            .any(|event| event["type"] == "step" && event["name"] == "provider-tool"),
        "the search call is a v3+ model-output event"
    );
    assert!(
        declared_events
            .iter()
            .any(|event| event["type"] == "step" && event["name"] == "source"),
        "the citation is a v3+ model-output event"
    );
    let events = chain_events(&session, "main", ..).await.unwrap();
    let content = events
        .iter()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::ModelContent(data) => Some(data),
            _ => None,
        })
        .expect("the complete content is stored");
    let stored = content
        .response_output
        .as_ref()
        .expect("the record is stored");
    assert_eq!(stored.model_id, "deepseek-flash");
    assert_eq!(stored.items[0]["signature"], "sig-中文");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.kind, dim_agent_types::EventKind::ApprovalRequest(_))),
        "provider search needs no approval"
    );
    assert_eq!(executed.load(Ordering::SeqCst), 0, "no local tool ran");
    let first = requests.lock().unwrap()[0].clone();
    assert_eq!(
        first.metadata.as_ref().unwrap().web_search,
        Some(true),
        "the first request carries the turn switch"
    );

    let next = declared
        .rpc("session.submit", json!({"sessionId":id,"text":"next"}))
        .await;
    assert_ok(&next);
    session.idle("main").await.unwrap();
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].metadata.as_ref().unwrap().web_search, None);
        let assistant = requests[1]
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .expect("the first answer is replayed in the next request");
        assert_eq!(
            assistant.response_output.as_ref().unwrap().items[0]["signature"],
            "sig-中文"
        );
        let empty = assistant_after(&requests[1]);
        assert!(!empty, "the assistant message precedes the new question");
    }

    let events = chain_events(&session, "main", ..).await.unwrap();
    let last = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            dim_agent_types::EventKind::ModelContent(data) => Some(data),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        last.response_output.as_ref().unwrap().items,
        Vec::<dim_agent_types::JsonObject>::new(),
        "an empty terminal array is a stored record"
    );

    server.shutdown();
    server.join().await.unwrap();
}

fn assistant_after(request: &ModelRequest) -> bool {
    request
        .messages
        .last()
        .is_some_and(|message| message.role == Role::Assistant)
}

#[tokio::test]
async fn the_switch_keeps_through_tool_continuations_and_ends_with_the_turn() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let executed = Arc::new(AtomicUsize::new(0));
    let server = server_with(
        Arc::new(GateModel {
            requests: requests.clone(),
            entered: Arc::new(tokio::sync::Semaphore::new(0)),
            release: Arc::new(tokio::sync::Semaphore::new(1)),
            tool_turn: true,
        }),
        Arc::new(CountingTools(executed.clone())),
    )
    .await;
    let mut client = client_with(&server, &[dim_agent_types::WEB_SEARCH_FEATURE]).await;
    let created = client
        .rpc("session.create", json!({"cwd":std::env::temp_dir(),"tools":["echo"],"permissionPolicy":{"preset":"full-access"}}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the session is loaded");

    session
        .input(
            InputMessageData {
                web_search: Some(true),
                ..InputMessageData::text("tool", Some(dim_agent_types::InputMode::Queue))
            },
            "main",
        )
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].metadata.as_ref().unwrap().web_search,
            Some(true)
        );
        assert_eq!(
            requests[1].metadata.as_ref().unwrap().web_search,
            Some(true),
            "a local tool continuation keeps the turn's switch"
        );
    }

    session
        .input(
            InputMessageData::text("plain", Some(dim_agent_types::InputMode::Queue)),
            "main",
        )
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    assert_eq!(
        requests.lock().unwrap()[2]
            .metadata
            .as_ref()
            .unwrap()
            .web_search,
        None,
        "the next turn begins with no switch"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn a_steer_sets_the_switch_for_the_next_request_of_its_turn() {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let server = server_with(
        Arc::new(GateModel {
            requests: requests.clone(),
            entered: entered.clone(),
            release: release.clone(),
            tool_turn: false,
        }),
        Arc::new(CountingTools(Arc::new(AtomicUsize::new(0)))),
    )
    .await;
    let mut client = client_with(&server, &[dim_agent_types::WEB_SEARCH_FEATURE]).await;
    let created = client
        .rpc("session.create", json!({"cwd":std::env::temp_dir(),"tools":["echo"],"permissionPolicy":{"preset":"full-access"}}))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut mobile = client_with(&server, &[]).await;
    assert_ok(
        &mobile
            .rpc("session.attach", json!({"sessionId":id,"portable":true}))
            .await,
    );
    let session = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the session is loaded");

    session
        .input(
            InputMessageData {
                web_search: Some(true),
                ..InputMessageData::text("first", Some(dim_agent_types::InputMode::Queue))
            },
            "main",
        )
        .await
        .unwrap();
    let permit = entered.acquire().await.unwrap();
    permit.forget();
    let submission_id = uuid::Uuid::new_v4().to_string();
    let steer = session
        .input(
            InputMessageData {
                web_search: Some(false),
                submission_id: Some(submission_id.clone()),
                ..InputMessageData::text("steer", Some(dim_agent_types::InputMode::Steer))
            },
            "main",
        )
        .await
        .unwrap();
    wait_input_applied(&session, &steer.id).await;
    assert_ok(&mobile.rpc("daemon.ping", json!({})).await);
    assert!(
        mobile
            .notices
            .iter()
            .all(|notice| notice["params"]["event"]["kind"] != "steer_inserted")
    );
    assert!(mobile.notices.iter().any(|notice| {
        let event = &notice["params"]["event"];
        event["kind"] == "user" && event["id"] == steer.id && event.get("submissionId").is_none()
    }));
    release.add_permits(1);
    session.idle("main").await.unwrap();
    let inserted = loop {
        let notice = mobile.notice("session.transcript.event").await;
        if notice["params"]["event"]["kind"] == "steer_inserted" {
            break notice;
        }
    };
    assert_eq!(inserted["params"]["sessionId"], id);
    assert_eq!(inserted["params"]["branchId"], "main");
    let event = &inserted["params"]["event"];
    assert_eq!(event["kind"], "steer_inserted");
    assert_eq!(event["inputId"], steer.id);
    assert!(event.get("submissionId").is_none());
    assert!(event.get("text").is_none());

    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "the steer drives the next request");
        assert_eq!(
            requests[0].metadata.as_ref().unwrap().web_search,
            Some(true)
        );
        assert_eq!(
            requests[1].metadata.as_ref().unwrap().web_search,
            None,
            "an explicit false on the steer turns the switch off for the next call"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
}

struct HeldTurn {
    server: RunningServer,
    client: Client,
    session_id: String,
    session: dim_agent_runtime::Session,
    requests: Arc<std::sync::Mutex<Vec<Arc<ModelRequest>>>>,
    release: Arc<tokio::sync::Semaphore>,
}

async fn held_turn(web_search: Option<bool>) -> HeldTurn {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let server = server_with(
        Arc::new(GateModel {
            requests: requests.clone(),
            entered: entered.clone(),
            release: release.clone(),
            tool_turn: false,
        }),
        Arc::new(CountingTools(Arc::new(AtomicUsize::new(0)))),
    )
    .await;
    let mut client = client_with(&server, &[dim_agent_types::WEB_SEARCH_FEATURE]).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":["echo"],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":session_id}))
            .await,
    );
    let session = server
        .agent()
        .unwrap()
        .get_session(&session_id)
        .expect("the session is loaded");
    session
        .input(
            InputMessageData {
                web_search,
                ..InputMessageData::text("first", Some(dim_agent_types::InputMode::Queue))
            },
            "main",
        )
        .await
        .unwrap();
    let permit = entered.acquire().await.unwrap();
    permit.forget();
    HeldTurn {
        server,
        client,
        session_id,
        session,
        requests,
        release,
    }
}

async fn wait_input_applied(session: &dim_agent_runtime::Session, input_id: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let events = chain_events(session, "main", ..).await.unwrap();
            if events.iter().any(|event| {
                matches!(&event.kind, dim_agent_types::EventKind::InputApplied(data) if data.input_id == input_id)
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the steer input is applied before releasing the held model call");
}

async fn assert_steered(
    held: &mut HeldTurn,
    queue_web_search: bool,
    steer_sequence: bool,
    expected_web_search: Option<bool>,
    expected_request: Option<bool>,
) {
    let queued = held
        .client
        .rpc(
            "session.submit",
            json!({"sessionId":held.session_id,"branchId":"main","text":"queued",
                "webSearch":queue_web_search}),
        )
        .await;
    assert_ok(&queued);
    let sequence = queued["result"]["event"]["sequence"].as_u64().unwrap();
    let input_id = queued["result"]["event"]["id"].as_str().unwrap().to_owned();
    let params = if steer_sequence {
        json!({"sessionId":held.session_id,"branchId":"main","inputId":input_id,
            "steerSequence":sequence})
    } else {
        json!({"sessionId":held.session_id,"branchId":"main","inputId":input_id,
            "steer":{"content":[{"type":"text","text":"explicit"}]}})
    };
    let reply = held.client.rpc("session.input.withdraw", params).await;
    assert_ok(&reply);
    assert_eq!(reply["result"]["status"], "deleted", "{reply}");
    let adopted = reply["result"]["steer"]["inputId"]
        .as_str()
        .unwrap()
        .to_owned();
    let events = chain_events(&held.session, "main", ..).await.unwrap();
    let steer = events
        .iter()
        .find(|event| event.id == adopted)
        .expect("the adopted Steer input is recorded");
    let dim_agent_types::EventKind::InputMessage(data) = &steer.kind else {
        panic!("{steer:?}");
    };
    let expected = if steer_sequence {
        json!({
            "user":{"content":[{"type":"text","text":"queued"}]},
            "mode":"steer",
            "web_search":queue_web_search
        })
    } else {
        json!({
            "user":{"content":[{"type":"text","text":"explicit"}]},
            "mode":"steer"
        })
    };
    assert_eq!(serde_json::to_value(data).unwrap(), expected);
    assert_eq!(data.web_search, expected_web_search);
    wait_input_applied(&held.session, &adopted).await;
    held.release.add_permits(1);
    held.session.idle("main").await.unwrap();
    let requests = held.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "the steer drives the next request");
    assert_eq!(
        requests[1].metadata.as_ref().unwrap().web_search,
        expected_request
    );
}

#[tokio::test]
async fn a_steer_sequence_carries_a_queued_search_switch() {
    let mut held = held_turn(None).await;
    assert_steered(&mut held, true, true, Some(true), Some(true)).await;
    held.server.shutdown();
    held.server.join().await.unwrap();
}

#[tokio::test]
async fn a_steer_sequence_carries_a_queued_search_off_switch() {
    let mut held = held_turn(Some(true)).await;
    assert_steered(&mut held, false, true, Some(false), None).await;
    held.server.shutdown();
    held.server.join().await.unwrap();
}

#[tokio::test]
async fn an_explicit_steer_keeps_the_turns_search_switch() {
    let mut held = held_turn(Some(true)).await;
    assert_steered(&mut held, false, false, None, Some(true)).await;
    held.server.shutdown();
    held.server.join().await.unwrap();
}
