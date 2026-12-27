use super::*;
use dim_agent_capabilities::{
    agent_loop::narrative::recall::{self, testing::Narrative},
    defaults,
    defaults::adapters::{EchoModel, MockTools},
    host::{
        HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStream, ToolDriver,
        ToolExecutionContext,
    },
};
use dim_agent_runtime::SessionLines;
use futures_util::StreamExt;
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct SplitReply;
impl ModelDriver for SplitReply {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let stream = EchoModel.invoke(request, connection, cancel).await?;
            Ok(Box::pin(stream.flat_map(|chunk| {
                let chunks = match chunk {
                    Ok(ModelChunk::Text(text)) if text.contains("UNIQUENEEDLE") => {
                        let at = text.find("NEEDLE").unwrap();
                        vec![
                            Ok(ModelChunk::Text(text[..at].into())),
                            Ok(ModelChunk::Text(text[at..].into())),
                        ]
                    }
                    chunk => vec![chunk],
                };
                futures_util::stream::iter(chunks)
            })) as ModelStream)
        })
    }
}

struct Touch;
impl ToolDriver for Touch {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut tools = MockTools.definitions();
        let mut touch = dim_agent_capabilities::tool_registry::definition(
            "touch",
            "Declare writing the file the input names.",
            json!({"type": "object", "additionalProperties": false, "properties": {
                "path": {"type": "string"}}}),
        );
        touch.risk = Some("session".into());
        tools.push(touch);
        tools
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        if call.name != "touch" {
            let mock: &'static MockTools = &MockTools;
            return mock.execute(call, context, cancel);
        }
        Box::pin(async move {
            let mut result = ToolResult::text("touched");
            result.effects = Some(vec![ToolEffect::FileWritten {
                path: call.input["path"].as_str().unwrap_or_default().to_owned(),
            }]);
            Ok(result)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_recall_verifies_indexed_candidates_and_fallbacks_against_the_same_full_projection()
{
    tokio::time::timeout(Duration::from_secs(90), async {
        let database = Database::new();
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(SplitReply),
        );
        defaults::tool_host(&mut builder, Arc::new(Touch));
        defaults::install(&mut builder);
        recall::install(&mut builder);
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(
                SessionConfig {
                    tools: None,
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        for message in [
            "first UNIQUENEEDLE",
            "a 中文 and İ message",
            "ordinary final message",
            r#"tool:touch {"path":"/work/src/parse.py"}"#,
        ] {
            session
                .submit(message.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            session.idle("main").await.unwrap();
        }
        for text in [
            "<note><note>Ready</note></note>",
            "<note><b></b></note>",
            "<note></note>",
            "plain first line\nsecond line",
        ] {
            session
                .input(
                    InputMessageData {
                        blocks: vec![dim_agent_capabilities::context::block::raw(
                            text.to_owned(),
                            None,
                        )],
                        mode: Some(InputMode::Queue),
                        ..InputMessageData::default()
                    },
                    "main",
                )
                .await
                .unwrap();
            session.idle("main").await.unwrap();
        }
        for arguments in [
            json!({"about":"uniqueneedle"}),
            json!({"about":"absentwordxyz"}),
            json!({"about":"un"}),
            json!({"about":"中文"}),
            json!({"about":"İ"}),
            json!({"about":"uniqueneedle","tool":"echo"}),
            json!({"about":"wrote /work/src/parse.py"}),
            json!({"about":"wrote"}),
            json!({}),
        ] {
            store.record_query_statistics();
            session
                .submit(format!("tool:recall {arguments}"), InputMode::Queue, "main")
                .await
                .unwrap();
            session.idle("main").await.unwrap();
            let statistics = store.take_query_statistics();
            let history = chain_events(&session, "main", ..).await.unwrap();
            let at = history
                .iter()
                .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
                .unwrap_or_else(|| {
                    panic!(
                        "Recall returned no tool result for {arguments}: {:?}",
                        history
                            .iter()
                            .map(|event| event.kind.key())
                            .collect::<Vec<_>>()
                    )
                });
            let EventKind::ToolResult(data) = &history[at].kind else {
                unreachable!()
            };
            let actual = &data.results.last().unwrap().result;
            let calling = history[..at]
                .iter()
                .rev()
                .find_map(|event| match &event.kind {
                    EventKind::TurnStart(data) => Some(data.turn_id.as_str()),
                    _ => None,
                })
                .unwrap();
            let expected =
                Narrative::new(&history[..at]).answer(calling, arguments.as_object().unwrap());
            assert_eq!(actual.content, expected.content, "{arguments}");
            if arguments == json!({}) {
                let ToolContent::Text(index) = &actual.content else {
                    panic!("{:?}", actual.content)
                };
                for title in [
                    " turn: note: <note>Ready</note> — ",
                    " turn: note: <b></b> — ",
                    " turn: note — ",
                    " turn: block: plain first line second line — ",
                ] {
                    assert!(index.contains(title), "{title} in {index}");
                }
            }
            if arguments["about"]
                .as_str()
                .is_some_and(|about| about.starts_with("wrote"))
            {
                let ToolContent::Text(text) = &actual.content else {
                    panic!("{arguments}: {:?}", actual.content)
                };
                assert!(text.contains("called touch"), "{arguments}: {text}");
            }
            assert_eq!(
                actual.is_error.unwrap_or(false),
                expected.is_error.unwrap_or(false),
                "{arguments}"
            );
            if arguments["about"] == "uniqueneedle" {
                assert!(
                    statistics
                        .iter()
                        .any(|statement| statement.plan.iter().any(|line| {
                            line.contains("timeline_text_fts")
                                && line.contains("VIRTUAL TABLE INDEX")
                        })),
                    "{statistics:?}"
                );
            }
        }
        agent.close().await.unwrap();
        store.close().await.unwrap();
        db.close().await.unwrap();
    })
    .await
    .expect("SQLite Recall flow");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_selects_a_caseless_unicode_candidate_and_uses_the_index() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let database = Database::new();
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(SplitReply),
        );
        defaults::tool_host(&mut builder, Arc::new(Touch));
        defaults::install(&mut builder);
        recall::install(&mut builder);
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(
                SessionConfig {
                    tools: None,
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        for message in [
            "第一行写中文词汇在内容里",
            "ordinary second line かな",
            "ordinary third line",
        ] {
            session
                .submit(message.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            session.idle("main").await.unwrap();
        }
        for (arguments, indexed) in [
            (json!({"about":"中文词汇"}), true),
            (json!({"about":"中文"}), false),
        ] {
            store.record_query_statistics();
            session
                .submit(format!("tool:recall {arguments}"), InputMode::Queue, "main")
                .await
                .unwrap();
            session.idle("main").await.unwrap();
            let statistics = store.take_query_statistics();
            let history = chain_events(&session, "main", ..).await.unwrap();
            let at = history
                .iter()
                .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
                .unwrap_or_else(|| panic!("Recall returned no tool result for {arguments}"));
            let EventKind::ToolResult(data) = &history[at].kind else {
                unreachable!()
            };
            let actual = &data.results.last().unwrap().result;
            let calling = history[..at]
                .iter()
                .rev()
                .find_map(|event| match &event.kind {
                    EventKind::TurnStart(data) => Some(data.turn_id.as_str()),
                    _ => None,
                })
                .unwrap();
            let expected =
                Narrative::new(&history[..at]).answer(calling, arguments.as_object().unwrap());
            assert_eq!(actual.content, expected.content, "{arguments}");
            let uses_index = statistics.iter().any(|statement| {
                statement.plan.iter().any(|line| {
                    line.contains("timeline_text_fts") && line.contains("VIRTUAL TABLE INDEX")
                })
            });
            assert_eq!(
                uses_index,
                indexed,
                "Recall {arguments} must {} the trigram index: {statistics:?}",
                if indexed { "use" } else { "skip" }
            );
        }
        agent.close().await.unwrap();
        store.close().await.unwrap();
        db.close().await.unwrap();
    })
    .await
    .expect("SQLite Recall flow");
}

struct Collect;
impl ToolDriver for Collect {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut tools = MockTools.definitions();
        let mut collect = dim_agent_capabilities::tool_registry::definition(
            "collect",
            "Return a bundle with context messages.",
            json!({"type": "object", "additionalProperties": false, "properties": {
                "tag": {"type": "string"}}}),
        );
        collect.risk = Some("session".into());
        tools.push(collect);
        tools
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        if call.name != "collect" {
            let mock: &'static MockTools = &MockTools;
            return mock.execute(call, context, cancel);
        }
        Box::pin(async move {
            let mut result = ToolResult::text("plain bundle");
            result.context_messages =
                Some((0..100).map(|_| Message::text(Role::User, "m")).collect());
            Ok(result)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_numeric_about_keeps_origins_whose_number_only_the_rendering_adds() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let database = Database::new();
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(EchoModel),
        );
        defaults::tool_host(&mut builder, Arc::new(Collect));
        defaults::install(&mut builder);
        recall::install(&mut builder);
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(
                SessionConfig {
                    tools: None,
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        session
            .submit(
                "tool:collect {\"tag\":\"abc\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        let history = chain_events(&session, "main", ..).await.unwrap();
        let at = history
            .iter()
            .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
            .unwrap();
        let EventKind::ToolResult(data) = &history[at].kind else {
            unreachable!()
        };
        let result = &data.results.last().unwrap().result;
        assert_eq!(
            result.context_messages.as_ref().map(Vec::len),
            Some(100),
            "the result carries the messages whose count renders as 100"
        );
        let payload =
            serde_json::to_string(&(result.content.clone(), result.context_messages.clone()))
                .unwrap();
        assert!(
            !payload.contains("100"),
            "the raw tool payload must not carry the rendered count: {payload}"
        );
        session
            .submit("ordinary follow-up".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        session
            .submit(
                "tool:recall {\"about\":\"100\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        let history = chain_events(&session, "main", ..).await.unwrap();
        let at = history
            .iter()
            .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
            .unwrap();
        let EventKind::ToolResult(data) = &history[at].kind else {
            unreachable!()
        };
        let actual = &data.results.last().unwrap().result;
        let calling = history[..at]
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::TurnStart(data) => Some(data.turn_id.as_str()),
                _ => None,
            })
            .unwrap();
        let arguments = json!({"about":"100"});
        let expected =
            Narrative::new(&history[..at]).answer(calling, arguments.as_object().unwrap());
        assert_eq!(actual.content, expected.content, "{arguments}");
        let ToolContent::Text(text) = &actual.content else {
            panic!("{:?}", actual.content)
        };
        assert!(
            text.contains("collect"),
            "the recall answer must return the item whose number only the rendering adds: {text}"
        );
        agent.close().await.unwrap();
        store.close().await.unwrap();
        db.close().await.unwrap();
    })
    .await
    .expect("numeric about keeps rendered origins");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_prefers_a_short_safe_word_over_a_longer_unsafe_unicode_word() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let database = Database::new();
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(EchoModel),
        );
        defaults::tool_host(&mut builder, Arc::new(Collect));
        defaults::install(&mut builder);
        recall::install(&mut builder);
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(
                SessionConfig {
                    tools: None,
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        session
            .submit(
                "tool:collect {\"tag\":\"abc\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        store.record_query_statistics();
        session
            .submit(
                "tool:recall {\"about\":\"abc 中文100\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        let statistics = store.take_query_statistics();
        let uses_index = statistics.iter().any(|statement| {
            statement.plan.iter().any(|line| {
                line.contains("timeline_text_fts") && line.contains("VIRTUAL TABLE INDEX")
            })
        });
        assert!(
            uses_index,
            "the short safe word must narrow through the index: {statistics:?}"
        );
        let history = chain_events(&session, "main", ..).await.unwrap();
        let at = history
            .iter()
            .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
            .unwrap();
        let EventKind::ToolResult(data) = &history[at].kind else {
            unreachable!()
        };
        let actual = &data.results.last().unwrap().result;
        let calling = history[..at]
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::TurnStart(data) => Some(data.turn_id.as_str()),
                _ => None,
            })
            .unwrap();
        let arguments = json!({"about":"abc 中文100"});
        let expected =
            Narrative::new(&history[..at]).answer(calling, arguments.as_object().unwrap());
        assert_eq!(actual.content, expected.content, "{arguments}");
        agent.close().await.unwrap();
        store.close().await.unwrap();
        db.close().await.unwrap();
    })
    .await
    .expect("short safe word wins over a longer unsafe word");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_prefers_a_short_safe_word_over_a_longer_case_bearing_word() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let database = Database::new();
        let db = SqliteStorage::open(database.0.clone()).unwrap();
        let store = SqliteTimelineStore::new(db.clone());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_model_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(EchoModel),
        );
        defaults::tool_host(&mut builder, Arc::new(Collect));
        defaults::install(&mut builder);
        recall::install(&mut builder);
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        let agent = MinimalHost::start(&builder).await.unwrap();
        let session = agent
            .create_session(
                SessionConfig {
                    tools: None,
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
            .unwrap();
        session
            .submit(
                "tool:collect {\"tag\":\"abc\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        store.record_query_statistics();
        session
            .submit(
                "tool:recall {\"about\":\"abc überraschung\"}".into(),
                InputMode::Queue,
                "main",
            )
            .await
            .unwrap();
        session.idle("main").await.unwrap();
        let statistics = store.take_query_statistics();
        let uses_index = statistics.iter().any(|statement| {
            statement.plan.iter().any(|line| {
                line.contains("timeline_text_fts") && line.contains("VIRTUAL TABLE INDEX")
            })
        });
        assert!(
            uses_index,
            "the short safe word must narrow through the index: {statistics:?}"
        );
        let history = chain_events(&session, "main", ..).await.unwrap();
        let at = history
            .iter()
            .rposition(|event| matches!(event.kind, EventKind::ToolResult(_)))
            .unwrap();
        let EventKind::ToolResult(data) = &history[at].kind else {
            unreachable!()
        };
        let actual = &data.results.last().unwrap().result;
        let calling = history[..at]
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::TurnStart(data) => Some(data.turn_id.as_str()),
                _ => None,
            })
            .unwrap();
        let arguments = json!({"about":"abc überraschung"});
        let expected =
            Narrative::new(&history[..at]).answer(calling, arguments.as_object().unwrap());
        assert_eq!(actual.content, expected.content, "{arguments}");
        agent.close().await.unwrap();
        store.close().await.unwrap();
        db.close().await.unwrap();
    })
    .await
    .expect("short safe word wins over a longer case-bearing word");
}
