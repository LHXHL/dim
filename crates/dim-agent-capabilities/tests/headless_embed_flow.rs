use dim_agent_capabilities::defaults;
use dim_agent_capabilities::history::HistoryRenderer;
use dim_agent_capabilities::host::{
    HostError, HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelRequest, ModelStopReason,
    ModelStream, ToolDriver, ToolExecutionContext,
};
use dim_agent_capabilities::tool_registry::definition;
use dim_agent_runtime::testing::{MinimalHost, SessionLines, chain_events};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, MemoryTimelineStore, QueryComparison, QueryFilter, QueryOperand,
    QueryOutput, QueryPage, QuerySelect, QuerySpec, SessionConfig, StoredEvent, TimelineKey,
    TimelineReadScope, TimelineReadSegment, TimelineStoreBinding, evaluate_timeline_query,
};
use dim_agent_types::{
    AgentEvent, EventKind, InputMessageData, InputMode, JsonObject, ToolCall, ToolContent,
    ToolDefinition, ToolResult,
};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct RecordingModel {
    calls: AtomicUsize,
    seen_models: Mutex<Vec<String>>,
}

impl RecordingModel {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            seen_models: Mutex::new(Vec::new()),
        }
    }
}

impl ModelDriver for RecordingModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.seen_models
            .lock()
            .unwrap()
            .push(format!("{}:{}", request.provider_id, request.model_id));
        let turn = self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let message_id = format!("msg-{turn}");
            let chunks = if turn == 0 {
                let mut input = JsonObject::new();
                input.insert("text".into(), serde_json::Value::String("headless".into()));
                let call = ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    input,
                };
                vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::ToolStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(ModelChunk::ToolUse(call)),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::ToolUse,
                    }),
                ]
            } else {
                vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::Text("headless-reply".into())),
                    Ok(ModelChunk::TextEnd),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::EndTurn,
                    }),
                ]
            };
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

struct EchoTool;

impl ToolDriver for EchoTool {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![definition(
            "echo",
            "Echo input text.",
            serde_json::json!({
                "type": "object",
                "required": ["text"],
                "additionalProperties": false,
                "properties": {
                    "text": { "type": "string" }
                }
            }),
        )]
    }

    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            let text = call
                .input
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| HostError::failed("echo requires a string text field"))?;
            Ok(ToolResult::text(text))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_embedder_runs_session_and_queries_memory_timeline() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut config = SessionConfig::default();
        let mut changed = config.clone();
        changed.cwd = "/other".into();
        assert_eq!(config, SessionConfig::default());
        assert_ne!(config, changed);
        config.permission_policy.allowed_tools = vec!["echo".into()];

        let store = Arc::new(MemoryTimelineStore::default());
        let model = Arc::new(RecordingModel::new());

        let mut builder = AgentBuilder::new(AgentConfig::default());
        builder.timeline_store(TimelineStoreBinding::new(store));
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            model.clone(),
        );
        defaults::tool_host(&mut builder, Arc::new(EchoTool));
        defaults::install(&mut builder);

        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(config, Default::default())
            .await
            .unwrap();
        session
            .submit("run".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        session.idle("main").await.unwrap();

        let events = chain_events(&session, "main", ..).await.unwrap();
        assert!(
            events.iter().any(|event| {
                matches!(
                    &event.kind,
                    EventKind::ToolResult(data)
                        if data.results.iter().any(|item| item.result.content == ToolContent::Text("headless".into()))
                )
            }),
            "expected echo ToolResult in {events:?}"
        );
        assert!(events.iter().any(|event| {
            matches!(&event.kind, EventKind::Text(data) if data.delta == "headless-reply")
        }));
        assert_eq!(
            model.seen_models.lock().unwrap().as_slice(),
            ["mock:deterministic", "mock:deterministic"]
        );

        let stored = vec![
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "ev-1".into(),
                    sequence: 1,
                    create_at: 0,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text("hello", None)),
                }),
                trace: None,
                batch_end: 1,
            },
            StoredEvent {
                event: Arc::new(AgentEvent {
                    id: "ev-2".into(),
                    sequence: 2,
                    create_at: 1,
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::InputMessage(InputMessageData::text("world", None)),
                }),
                trace: None,
                batch_end: 2,
            },
        ];
        let scope = TimelineReadScope {
            key: TimelineKey {
                session_id: "headless".into(),
                branch_id: "main".into(),
            },
            through: 2,
            segments: vec![TimelineReadSegment {
                branch_id: "main".into(),
                from: 1,
                through: 2,
                stored_through: 2,
                tail: Vec::new(),
            }],
        };
        let query = QuerySpec {
            filter: Some(QueryFilter::Compare {
                left: QueryOperand::Field { path: "id".into() },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value {
                    value: serde_json::json!("ev-2"),
                },
            }),
            select: QuerySelect::Events,
            group_by: Vec::new(),
            pick: None,
            order_by: Vec::new(),
        };
        let page = QueryPage {
            limit: NonZeroU64::new(10).unwrap(),
            after: None,
        };
        let reply =
            evaluate_timeline_query(&[stored.as_slice()], &scope, &query, Some(&page)).unwrap();
        match reply.result {
            QueryOutput::Events { events } => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].event.id, "ev-2");
            }
            other => panic!("expected events output, got {other:?}"),
        }

        session.close().await.unwrap();
        agent.close().await.unwrap();
    })
    .await
    .expect("headless embed flow completed");
}
