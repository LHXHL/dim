use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_capabilities::{
    context::model::ProductContextModel,
    context::summary_strategy::{ProductSummaryStrategyConfig, ProductSummaryStrategyPlugin},
};

const WINDOW: u64 = 1_000_000;
const OUTPUT: u64 = 131_072;

fn step(tokens: usize) -> String {
    format!("next {}", "压缩上下文".repeat(tokens * 4 / 15))
}

fn usage(prompt_tokens: f64) -> Usage {
    Usage {
        prompt_tokens,
        completion_tokens: 1.,
        total_tokens: prompt_tokens + 1.,
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
        cost: None,
        currency: None,
    }
}

fn stream(text: &str, usage: Usage) -> ModelStream {
    Box::pin(futures_util::stream::iter(vec![
        Ok(ModelChunk::MessageStart {
            message_id: "reply".into(),
        }),
        Ok(ModelChunk::Text(text.into())),
        Ok(ModelChunk::Usage(usage)),
        Ok(ModelChunk::MessageStop {
            message_id: "reply".into(),
            reason: ModelStopReason::EndTurn,
        }),
    ]))
}

fn serialized(request: &ModelRequest) -> f64 {
    serde_json::to_vec(request).unwrap().len() as f64 / 4.
}

fn summarizer(request: &ModelRequest) -> bool {
    request.metadata.as_ref().is_some_and(|m| m.handover)
        || matches!(request.system.as_deref(),
        Some(SystemPrompt::Text(text)) if text.starts_with("You summarize a coding session"))
}

pub(super) fn context_too_long() -> HostError {
    HostError::Failed {
        message: "The conversation is longer than the model accepts: This model's maximum context length is 1000000 tokens.. Compact the conversation or start a new session.".into(),
        budget: None,
        kind: HostErrorKind::Http {
            status: Some(400),
            code: Some("context_length_exceeded".into()),
        },
        model: Some(Box::new(ModelFailureFacts {
            http_rejection: true,
            kind: ModelFailureKind::ContextTooLong,
            reason: Some("This model's maximum context length is 1000000 tokens".into()),
            status: Some(400),
            provider_code: Some("context_length_exceeded".into()),
            request_id: None,
            cause: Vec::new(),
            retry_after: None,
            attempts: 1,
            waited: Duration::ZERO,
            retry_after_stop: None,
            retry_forbidden: false,
        })),
        presentation: None,
    }
}

#[derive(Clone, Debug, Default)]
struct Call {
    summarizer: bool,
    tokens: f64,
}

pub(super) struct Rejecting {
    cap: f64,
    calls: std::sync::Mutex<Vec<Call>>,
}
impl Rejecting {
    pub(super) fn new(cap: f64) -> Arc<Self> {
        Arc::new(Self {
            cap,
            calls: Default::default(),
        })
    }
    pub(super) fn counts(&self) -> Vec<f64> {
        self.conversation().iter().map(|call| call.tokens).collect()
    }
    fn conversation(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| !call.summarizer)
            .cloned()
            .collect()
    }
    fn summaries(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.summarizer)
            .cloned()
            .collect()
    }
}
impl ModelDriver for Rejecting {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let summarizer = summarizer(&request);
        let tokens = serialized(&request);
        self.calls.lock().unwrap().push(Call { summarizer, tokens });
        let cap = self.cap;
        Box::pin(async move {
            if tokens > cap {
                return Err(context_too_long());
            }
            Ok(stream(
                if summarizer {
                    super::product_summary::COMPLETE
                } else {
                    "好"
                },
                usage(tokens),
            ))
        })
    }
}

struct ToolThenReject(AtomicUsize);
impl ModelDriver for ToolThenReject {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        if summarizer(&request) {
            return Box::pin(
                async move { Ok(stream(super::product_summary::COMPLETE, usage(1.))) },
            );
        }
        let tool_result = request.messages.iter().any(|message| {
            matches!(&message.content, MessageContent::Parts(parts)
                if parts.iter().any(|part| matches!(part, MessagePart::ToolResult { .. })))
        });
        let use_tool = request
            .messages
            .iter()
            .rev()
            .find_map(|message| {
                (message.role == Role::User).then(|| match &message.content {
                    MessageContent::Text(text) => Some(text.contains("use the tool")),
                    MessageContent::Parts(_) => None,
                })
            })
            .flatten()
            .unwrap_or(false);
        if tool_result {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async move {
                if call == 0 {
                    Err(context_too_long())
                } else {
                    Ok(stream("done", usage(1.)))
                }
            });
        }
        if !use_tool {
            return Box::pin(async move { Ok(stream("ok", usage(1.))) });
        }
        Box::pin(async move {
            Ok(Box::pin(futures_util::stream::iter(vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "tool-turn".into(),
                }),
                Ok(ModelChunk::ToolStart {
                    id: "echo-call".into(),
                    name: "echo".into(),
                }),
                Ok(ModelChunk::ToolUse(ToolCall {
                    id: "echo-call".into(),
                    name: "echo".into(),
                    input: serde_json::from_value(serde_json::json!({"text":"tool result"}))
                        .unwrap(),
                })),
                Ok(ModelChunk::MessageStop {
                    message_id: "tool-turn".into(),
                    reason: ModelStopReason::ToolUse,
                }),
            ])) as ModelStream)
        })
    }
}

struct TextThenReject;
impl ModelDriver for TextThenReject {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        if summarizer(&request) {
            return Box::pin(
                async move { Ok(stream(super::product_summary::COMPLETE, usage(1.))) },
            );
        }
        Box::pin(async {
            Ok(Box::pin(futures_util::stream::iter(vec![
                Ok(ModelChunk::MessageStart {
                    message_id: "reply".into(),
                }),
                Ok(ModelChunk::Text("partial".into())),
                Err(context_too_long()),
            ])) as ModelStream)
        })
    }
}

pub(super) struct Honest {
    window: f64,
    calls: std::sync::Mutex<Vec<Call>>,
}
impl Honest {
    pub(super) fn new(window: f64) -> Arc<Self> {
        Arc::new(Self {
            window,
            calls: Default::default(),
        })
    }
    pub(super) fn counts(&self) -> Vec<f64> {
        self.conversation()
            .iter()
            .map(|call| 2. * call.tokens)
            .collect()
    }
    fn conversation(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| !call.summarizer)
            .cloned()
            .collect()
    }
}
impl ModelDriver for Honest {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let summarizer = summarizer(&request);
        let tokens = serialized(&request);
        self.calls.lock().unwrap().push(Call { summarizer, tokens });
        let real = 2. * tokens;
        let window = self.window;
        Box::pin(async move {
            if real > window {
                return Err(context_too_long());
            }
            Ok(stream(
                if summarizer {
                    super::product_summary::COMPLETE
                } else {
                    "好"
                },
                usage(real),
            ))
        })
    }
}

struct Local;
impl ResolveModelConnection for Local {
    fn resolve(
        &self,
        _: Arc<ModelRequest>,
        _: CancellationToken,
    ) -> HostFuture<'_, ResolvedModelConnection> {
        Box::pin(async {
            Ok(ResolvedModelConnection {
                connection: ModelConnection::Local,
                failure_policy: None,
                recovery: None,
            })
        })
    }
}

struct BigSystem(usize);
impl PrepareContext for BigSystem {
    fn prepare(
        &self,
        request: Arc<ModelRequest>,
        _: ContextSource,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        let body = "x".repeat(self.0);
        let mut request = (*request).clone();
        request.system = Some(Arc::new(SystemPrompt::Text(body)));
        Box::pin(async move { Ok(Arc::new(request)) })
    }
}

struct IdentityContext;
impl PrepareContext for IdentityContext {
    fn prepare(
        &self,
        request: Arc<ModelRequest>,
        _: ContextSource,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        Box::pin(async move { Ok(request) })
    }
}

struct Skipping;
impl CompactionStrategy for Skipping {
    fn name(&self) -> &str {
        "skipping"
    }
    fn replacement_size(&self, model: &dyn ContextModel, _: f64) -> f64 {
        model.count_tokens(&ModelRequest::new("", "", Vec::new()))
    }
    fn compact(&self, _: CompactionInput, _: CancellationToken) -> HostFuture<'_, StrategyOutcome> {
        Box::pin(async {
            Ok(StrategyOutcome::Skipped {
                reason: "nothing_to_compact".into(),
                diagnostics: StrategyDiagnostics {
                    model_call_count: 0,
                    model_usage: None,
                    record: CompactionStrategyRecord {
                        kind: "skipping".into(),
                        details: Default::default(),
                    },
                },
            })
        })
    }
}

enum Strategy {
    Product,
    Connection(Arc<dyn ResolveModelConnection>),
    Custom(Arc<dyn CompactionStrategy>),
    Counting(Arc<CountResolutions>),
}

async fn session_with(
    driver: Arc<dyn ModelDriver>,
    strategy: Strategy,
    prepare: Arc<dyn PrepareContext>,
    window: u64,
    output: u64,
    tools: SessionTools,
) -> (MinimalHost, dim_agent_runtime::Session) {
    let resolver: Arc<dyn ResolveContextModel> = match &strategy {
        Strategy::Counting(counter) => counter.clone(),
        _ => Arc::new(ProductContextModel),
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(TimelineStoreBinding::new(Arc::new(
        MemoryTimelineStore::default(),
    )));
    builder
        .session_value(Arc::new(ToolHost::new(Arc::new(MockTools))))
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(prepare)))
        .session_value(Arc::new(ContextModelHost(Some(resolver))));
    let connection: Arc<dyn ResolveModelConnection> = match &strategy {
        Strategy::Connection(connection) => connection.clone(),
        _ => Arc::new(Local),
    };
    match strategy {
        Strategy::Product | Strategy::Connection(_) | Strategy::Counting(_) => {
            builder.require_feature(Feature::new("ProductSummaryStrategy").session(
                "ProductSummaryStrategy",
                move |names| {
                    Ok(Box::new(ProductSummaryStrategyPlugin::new(
                        names,
                        ProductSummaryStrategyConfig::default(),
                    )?))
                },
            ));
        }
        Strategy::Custom(strategy) => {
            builder.session_value(Arc::new(CompactionStrategyHost(Some(strategy))));
        }
    }
    builder.require_feature(
        Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
            Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
        }),
    );
    let snapshot = serde_json::json!({
        "target": {"providerId": "local", "modelId": "small"},
        "capabilities": {"modalities": ["text"], "toolCalling": true, "streaming": true,
            "structuredOutput": false, "vision": false, "audio": false, "reasoning": false,
            "contextWindow": window, "maxOutputTokens": output}
    });
    let snapshot: ModelCapabilitySnapshot = serde_json::from_value(snapshot).unwrap();
    defaults::install_with_prompt(
        &mut builder,
        Arc::new(EmptyPrompt),
        Some(ConfigureUpdate {
            sources: Vec::new(),
            model: Some(ModelSelection {
                provider_id: "local".into(),
                model_id: "small".into(),
                capability_snapshot: Some(snapshot),
                config: None,
                metadata: None,
            }),
        }),
    );
    let agent = MinimalHost::start_with(&builder, |root, _| {
        root.provide(ModelHost(driver))?;
        root.provide(ProviderConnectionResolver(connection))?;
        Ok(())
    })
    .await
    .unwrap();
    let tools = match tools {
        SessionTools::None => Some(Vec::new()),
        SessionTools::All => Some(vec!["echo".into()]),
    };
    let session = agent
        .create_session(
            SessionConfig {
                tools,
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    (agent, session)
}

enum SessionTools {
    None,
    All,
}

async fn session_without_a_policy(
    driver: Arc<dyn ModelDriver>,
) -> (MinimalHost, dim_agent_runtime::Session) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder
        .session_value(Arc::new(ToolHost::new(Arc::new(MockTools))))
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)));
    builder.require_feature(
        Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
            Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
        }),
    );
    let snapshot = serde_json::json!({
        "target": {"providerId": "local", "modelId": "small"},
        "capabilities": {"modalities": ["text"], "toolCalling": true, "streaming": true,
            "structuredOutput": false, "vision": false, "audio": false, "reasoning": false,
            "contextWindow": WINDOW, "maxOutputTokens": OUTPUT}
    });
    let snapshot: ModelCapabilitySnapshot = serde_json::from_value(snapshot).unwrap();
    defaults::install_with_prompt(
        &mut builder,
        Arc::new(EmptyPrompt),
        Some(ConfigureUpdate {
            sources: Vec::new(),
            model: Some(ModelSelection {
                provider_id: "local".into(),
                model_id: "small".into(),
                capability_snapshot: Some(snapshot),
                config: None,
                metadata: None,
            }),
        }),
    );
    let agent = MinimalHost::start_with(&builder, |root, _| {
        root.provide(ModelHost(driver))?;
        root.provide(ProviderConnectionResolver(Arc::new(Local)))?;
        Ok(())
    })
    .await
    .unwrap();
    let session = agent
        .create_session(
            SessionConfig {
                tools: Some(Vec::new()),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    (agent, session)
}

#[derive(Clone, Debug, Default)]
struct Turn {
    estimate: Option<f64>,
    start: Option<CompactionTrigger>,
    result: Option<&'static str>,
    ended: Option<&'static str>,
    error: Option<String>,
    budgets: Vec<Option<bool>>,
    failures: Vec<ModelFailure>,
    compactions: usize,
    completed_compactions: usize,
}
impl Turn {
    fn from(tail: &[Arc<AgentEvent>]) -> Self {
        let mut turn = Self::default();
        for event in tail {
            match &event.kind {
                EventKind::ContextBudget(data) => {
                    turn.estimate = Some(data.estimated_input_tokens);
                }
                EventKind::ContextCompactionStart(data) => turn.start = Some(data.trigger),
                EventKind::ContextCompaction(data) => {
                    turn.compactions += 1;
                    turn.result = Some(match &data.outcome {
                        ContextCompactionResult::Completed { .. } => {
                            turn.completed_compactions += 1;
                            "completed"
                        }
                        ContextCompactionResult::Failed { .. } => "failed",
                        ContextCompactionResult::Skipped { .. } => "skipped",
                        ContextCompactionResult::Cancelled { .. } => "cancelled",
                    });
                }
                EventKind::ModelOutputEnd(data) => {
                    if let ModelOutputOutcome::Failed {
                        budget, failure, ..
                    } = &data.outcome
                    {
                        turn.failures.extend(failure.as_deref().cloned());
                        turn.budgets.push(Some(budget.is_some()));
                    }
                }
                EventKind::TurnEnd(data) => {
                    turn.ended = Some(match &data.outcome {
                        TurnOutcome::Completed { .. } => "completed",
                        TurnOutcome::Failed { error } => {
                            turn.error = Some(error.clone());
                            "failed"
                        }
                        TurnOutcome::Cancelled { .. } => "cancelled",
                    });
                }
                _ => {}
            }
        }
        turn
    }
}

struct Fed {
    session: dim_agent_runtime::Session,
    turns: Vec<Turn>,
    seen: usize,
}
impl Fed {
    fn new(session: dim_agent_runtime::Session) -> Self {
        Self {
            session,
            turns: Vec::new(),
            seen: 0,
        }
    }
    async fn feed(&mut self, text: String) -> &Turn {
        self.session
            .submit(text, InputMode::Queue, "main")
            .await
            .unwrap();
        self.session.idle("main").await.unwrap();
        let events = chain_events(&self.session, "main", ..).await.unwrap();
        let turn = Turn::from(&events[self.seen..]);
        self.seen = events.len();
        self.turns.push(turn);
        self.turns.last().unwrap()
    }
}

fn printed(turns: &[Turn]) {
    for (index, turn) in turns.iter().enumerate() {
        println!(
            "turn {index}: estimate={:?} start={:?} result={:?} ended={:?} budgets={:?}",
            turn.estimate.map(|value| value.round()),
            turn.start,
            turn.result,
            turn.ended,
            turn.budgets
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_rejection_compacts_once_and_the_turn_continues() {
    let driver = Rejecting::new(26_000.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    for _ in 0..3 {
        let turn = fed.feed(step(8_000)).await.clone();
        assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    }
    let overflow = fed.feed(step(2_300)).await.clone();
    assert_eq!(
        overflow.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{overflow:?}"
    );
    assert_eq!(overflow.result, Some("completed"), "{overflow:?}");
    assert_eq!(overflow.ended, Some("completed"), "{overflow:?}");
    assert_eq!(
        overflow.budgets,
        [Some(true)],
        "the rejected request asked for one recovery: {overflow:?}"
    );
    let calls = driver.conversation();
    assert_eq!(calls.len(), 5, "four turns and one retry: {calls:?}");
    assert!(calls[3].tokens > 26_000., "{calls:?}");
    assert!(calls[4].tokens <= 26_000., "{calls:?}");
    let summaries = driver.summaries();
    assert_eq!(summaries.len(), 2, "{summaries:?}");
    assert!(summaries[0].tokens > 26_000., "{summaries:?}");
    assert!(summaries[1].tokens <= 26_000., "{summaries:?}");

    let short = fed.feed("still here".into()).await.clone();
    assert_eq!(short.ended, Some("completed"), "{short:?}");
    let next = fed.feed(step(8_000)).await.clone();
    assert_eq!(
        next.ended,
        Some("completed"),
        "the next large message still fits the recovered context: {next:?}"
    );
    assert_eq!(
        fed.turns.iter().filter(|turn| turn.start.is_some()).count(),
        1,
        "one rejection compacts one context"
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_rejection_after_recovery_fails_with_its_contributors() {
    let driver = Rejecting::new(25_500.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(BigSystem(90_000)),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let warm = fed.feed(step(2_000)).await.clone();
    assert_eq!(warm.ended, Some("completed"), "{warm:?}");
    let turn = fed.feed(step(12_000)).await.clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.compactions, 1, "{turn:?}");
    assert_eq!(turn.result, Some("completed"), "{turn:?}");
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(
        turn.budgets,
        [Some(true), Some(false)],
        "only the first rejection requests a recovery: {turn:?}"
    );
    let error = turn.error.as_deref().unwrap();
    assert!(error.contains("Largest estimated parts"), "{error}");
    assert!(error.contains("systemPrompt"), "{error}");
    assert_eq!(
        driver.conversation().len(),
        3,
        "the warm turn, the rejected request, and its retry: {:?}",
        driver.conversation()
    );
    assert!(matches!(driver.summaries().as_slice(), [handover, chunk]
        if handover.tokens > 25_500. && chunk.tokens <= 25_500.));
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_recovery_that_the_provider_still_rejects_does_not_compact_again() {
    let driver = Rejecting::new(40_000.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(BigSystem(160_000)),
        60_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed(step(15_000)).await.clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.compactions, 1, "{turn:?}");
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(
        turn.budgets,
        [Some(false)],
        "a locally compacted request cannot ask for another recovery: {turn:?}"
    );
    let error = turn.error.as_deref().unwrap();
    assert!(error.contains("Largest estimated parts"), "{error}");
    assert!(error.contains("systemPrompt"), "{error}");
    assert_eq!(
        driver.conversation().len(),
        1,
        "only the compacted request was sent: {:?}",
        driver.conversation()
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_before_the_rejection_runs_once_and_the_recovery_continues() {
    let driver = Arc::new(ToolThenReject(AtomicUsize::new(0)));
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::All,
    )
    .await;
    let mut fed = Fed::new(session);
    let warm = fed.feed(step(80_000)).await.clone();
    assert_eq!(warm.ended, Some("completed"), "{warm:?}");
    let turn = fed.feed("use the tool".into()).await.clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.budgets, [Some(true)], "{turn:?}");
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1, "the echo call settles once");
    assert_eq!(results[0].results.len(), 1);
    assert_eq!(results[0].results[0].result.content, "tool result".into());
    assert_ne!(results[0].results[0].result.is_error, Some(true));
    assert_eq!(
        events
            .iter()
            .filter(
                |event| matches!(&event.kind, EventKind::Text(data) if data.delta.contains("done"))
            )
            .count(),
        1
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_after_committed_text_fails_without_a_recovery() {
    let driver = Arc::new(TextThenReject);
    let (agent, session) = session_with(
        driver,
        Strategy::Product,
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("say something".into()).await.clone();
    assert_eq!(
        turn.start, None,
        "no compaction may replace the text: {turn:?}"
    );
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(
        turn.budgets,
        [Some(false)],
        "the failure carries no recovery budget: {turn:?}"
    );
    let error = turn.error.as_deref().unwrap();
    assert!(!error.contains("Largest estimated parts"), "{error}");
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    assert!(
        events.iter().any(
            |event| matches!(&event.kind, EventKind::Text(data) if data.delta.contains("partial"))
        ),
        "the committed text stays"
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_that_cannot_compact_names_what_occupies_the_context() {
    let driver = Rejecting::new(10_000.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Custom(Arc::new(Skipping)),
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed(step(40_000)).await.clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.result, Some("skipped"), "{turn:?}");
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    let error = turn.error.as_deref().unwrap();
    assert!(
        error.contains("Context recovery could not compact: nothing_to_compact"),
        "{error}"
    );
    assert!(error.contains("Largest estimated parts"), "{error}");
    assert!(error.contains("messages"), "{error}");
    let display = turn
        .failures
        .get(1)
        .expect("safe skipped compaction failure");
    assert_eq!(display.kind, ModelFailureKind::ContextTooLong);
    assert!(display.reason.as_deref().unwrap().contains("messages"));
    assert_eq!(display.attempts, 1);
    assert_eq!(driver.conversation().len(), 1);
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_without_a_compaction_policy_keeps_the_plain_failure() {
    let driver = Rejecting::new(0.);
    let (agent, session) = session_without_a_policy(driver.clone()).await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("hello".into()).await.clone();
    assert_eq!(turn.start, None, "{turn:?}");
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(
        turn.budgets,
        [Some(false)],
        "nothing can recover without a compaction policy: {turn:?}"
    );
    assert_eq!(driver.conversation().len(), 1);
    printed(&fed.turns);
    agent.close().await.unwrap();
}

fn honest_step() -> String {
    format!("next {}", "压缩上下文".repeat(50_000 / 15))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summary_overflow_on_an_oversized_message_recovers_once() {
    let driver = Honest::new(WINDOW as f64);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let mut baseline = 0.;
    for _ in 0..40 {
        let turn = fed.feed(honest_step()).await;
        baseline = 2. * driver.conversation().last().unwrap().tokens;
        if baseline >= 400_000. {
            assert!(turn.estimate() < 782_035.2, "{turn:?}");
            break;
        }
    }
    let before = driver.calls.lock().unwrap().len();
    let bytes = (2. * (WINDOW as f64 + 32_000. - baseline) + 120_000.) as usize;
    let turn = fed
        .feed(format!("next {}", "压缩上下文".repeat(bytes / 15)))
        .await
        .clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.result, Some("completed"), "{turn:?}");
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.compactions, 1);
    assert_eq!(turn.budgets, [Some(true)]);
    {
        let calls = driver.calls.lock().unwrap();
        let [original, handover, first, pieces @ .., retry] = &calls[before..] else {
            panic!("missing recovery calls: {:?}", &calls[before..])
        };
        assert!(!original.summarizer && 2. * original.tokens > driver.window);
        assert!(handover.summarizer && handover.tokens > original.tokens);
        assert!(first.summarizer && 2. * first.tokens > driver.window);
        assert!(
            pieces.len() >= 2
                && pieces
                    .iter()
                    .all(|call| call.summarizer && 2. * call.tokens <= driver.window)
        );
        assert!(!retry.summarizer && 2. * retry.tokens <= driver.window);
    }
    let next = fed.feed("still here".into()).await;
    assert_eq!(next.ended, Some("completed"), "{next:?}");
    assert_eq!(next.compactions, 0);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_summary_overflow_allows_one_smaller_resend_and_preserves_the_original_facts() {
    let driver = Honest::new(10_000.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let seed = fed.feed("hello".into()).await;
    assert_eq!(
        seed.ended,
        Some("completed"),
        "{seed:?} {:?}",
        driver.conversation()
    );
    let mut expected = manual_compaction::projected(&fed.session, "main").await;
    let input = step(720_000);
    expected.push(Message::text(Role::User, input.clone()));
    let turn = fed.feed(input).await.clone();
    assert_eq!(
        turn.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted),
        "{turn:?}"
    );
    assert_eq!(turn.result, Some("completed"), "{turn:?}");
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1, "{turn:?}");
    assert_eq!(turn.compactions, 1);
    assert_eq!(turn.budgets, [Some(true), Some(false)]);
    {
        let calls = driver.calls.lock().unwrap();
        assert_eq!(calls.len(), 11);
        let retry = calls.last().unwrap();
        assert!(
            !retry.summarizer
                && retry.tokens < calls[1].tokens
                && 2. * retry.tokens > driver.window
        );
        let rejected = &calls[1..10];
        assert_eq!(rejected.len(), 9, "{rejected:?}");
        assert!(!rejected[0].summarizer && rejected[1..].iter().all(|call| call.summarizer));
        assert!(rejected.iter().all(|call| 2. * call.tokens > driver.window));
        assert!(
            rejected[1..]
                .windows(2)
                .all(|pair| pair[1].tokens < pair[0].tokens)
        );
    }
    assert_eq!(
        {
            let events = chain_events(&fed.session, "main", ..).await.unwrap();
            let summary_error = events
                .iter()
                .find_map(|event| match &event.kind {
                    EventKind::ContextCompaction(ContextCompactionData {
                        outcome: ContextCompactionResult::Completed { diagnostics, .. },
                        ..
                    }) => diagnostics.strategy.details.get("summaryError")?.as_str(),
                    _ => None,
                })
                .unwrap();
            assert!(
                summary_error.contains("request budget exhausted"),
                "{summary_error}"
            );
            assert!(
                summary_error.contains("transcript entry"),
                "{summary_error}"
            );
            let start = events
                .iter()
                .find_map(|event| match &event.kind {
                    EventKind::ContextCompactionStart(data) => Some(data.through),
                    _ => None,
                })
                .unwrap();
            let context = HistoryRenderer::default()
                .replay_context(fed.session.line_of("main").unwrap().timeline(), start)
                .await
                .unwrap();
            dim_agent_capabilities::history::context_messages(
                &context,
                &project_context_history(&context).unwrap(),
            )
            .into_iter()
            .map(Arc::unwrap_or_clone)
            .collect::<Vec<_>>()
        },
        expected
    );
    let failure = turn.failures.get(1).expect("safe summary failure");
    assert_eq!(failure.kind, ModelFailureKind::ContextTooLong);
    assert_eq!(failure.attempts, 2);
    let reason = failure.reason.as_deref().unwrap();
    assert!(reason.contains("Largest estimated parts"));
    assert!(reason.contains("messages"));
    let error = turn.error.as_deref().unwrap();
    assert!(error.contains("longer than the model accepts"), "{error}");
    assert!(error.contains("Largest estimated parts"), "{error}");
    let projected = manual_compaction::projected(&fed.session, "main").await;
    assert!(
        serde_json::to_string(&projected)
            .unwrap()
            .contains("Recall")
    );
    let next = fed.feed("still here".into()).await.clone();
    assert_eq!(next.ended, Some("completed"), "{next:?}");
    assert_eq!(next.budgets, [Some(true)]);
    assert_eq!(next.compactions, 1);
    assert_eq!(
        fed.turns
            .iter()
            .filter(|turn| turn.completed_compactions > 0)
            .count(),
        2,
        "each turn gets one smaller resend"
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

impl Turn {
    fn estimate(&self) -> f64 {
        self.estimate.expect("the turn reports a context budget")
    }
}

#[derive(Default)]
struct CountResolutions {
    calls: AtomicUsize,
    at_rejection: AtomicUsize,
}

impl ResolveContextModel for CountResolutions {
    fn resolve(
        &self,
        request: Arc<ModelRequest>,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        ProductContextModel.resolve(request, cancel)
    }
}

impl ModelDriver for CountResolutions {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if summarizer(&request) {
                return Ok(stream("short", usage(100.)));
            }
            self.at_rejection
                .store(self.calls.load(Ordering::SeqCst), Ordering::SeqCst);
            Err(context_too_long())
        })
    }
}

#[tokio::test]
async fn a_final_rejection_needs_no_new_context_resolution() {
    let driver = Arc::new(CountResolutions::default());
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Counting(driver.clone()),
        Arc::new(BigSystem(160_000)),
        60_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed(step(15_000)).await;
    assert_eq!(turn.ended, Some("failed"));
    assert!(turn.error.as_deref().unwrap().contains("systemPrompt"));
    assert_eq!(
        driver.calls.load(Ordering::SeqCst),
        driver.at_rejection.load(Ordering::SeqCst),
        "diagnostics must reuse the prepared counter"
    );
    agent.close().await.unwrap();
}

struct HeldOverflow {
    during_summary: bool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    calls: AtomicUsize,
    sent: std::sync::Mutex<Vec<String>>,
}

impl ModelDriver for HeldOverflow {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let summary = summarizer(&request);
            let rejected = !summary && self.calls.fetch_add(1, Ordering::SeqCst) == 1;
            if !summary {
                self.sent
                    .lock()
                    .unwrap()
                    .push(serde_json::to_string(&request.messages).unwrap());
            }
            if (summary && self.during_summary) || (rejected && !self.during_summary) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            if rejected {
                return Err(context_too_long());
            }
            Ok(stream(
                if summary {
                    super::product_summary::COMPLETE
                } else {
                    "ok"
                },
                usage(serialized(&request)),
            ))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steer_before_rejection_or_during_recovery_reaches_the_first_resend() {
    for during_summary in [false, true] {
        let driver = Arc::new(HeldOverflow {
            during_summary,
            entered: Default::default(),
            release: Default::default(),
            calls: Default::default(),
            sent: Default::default(),
        });
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            Arc::new(IdentityContext),
            WINDOW,
            OUTPUT,
            SessionTools::None,
        )
        .await;
        let mut fed = Fed::new(session);
        assert_eq!(fed.feed(step(8_000)).await.ended, Some("completed"));
        let session = &fed.session;
        session
            .submit(step(8_000), InputMode::Queue, "main")
            .await
            .unwrap();
        tokio::time::timeout(FLOW_GUARD, driver.entered.notified())
            .await
            .unwrap();
        let steer = session
            .submit("STEER-MARKER".into(), InputMode::Steer, "main")
            .await
            .unwrap();
        let applied = manual_compaction::until(session, |events| {
            events.iter().any(|event| {
                matches!(&event.kind, EventKind::InputApplied(data) if data.input_id == steer.id)
            })
        })
        .await;
        manual_compaction::consumed(session, applied.last().unwrap().sequence).await;
        driver.release.notify_one();
        session.idle("main").await.unwrap();
        let events = chain_events(session, "main", ..).await.unwrap();
        let turn = Turn::from(&events[fed.seen..]);
        assert_eq!(turn.ended, Some("completed"), "{turn:?}");
        let consumed = events.iter().filter(|event| {
            matches!(&event.kind, EventKind::InputConsumed(data) if data.input_id == steer.id)
        });
        assert_eq!(consumed.count(), 1);
        {
            let sent = driver.sent.lock().unwrap();
            assert_eq!(
                sent[2].matches("STEER-MARKER").count(),
                1,
                "first resend, during_summary={during_summary}"
            );
            assert_eq!(sent.len(), 3);
        }
        assert_eq!(turn.compactions, usize::from(during_summary));
        agent.close().await.unwrap();
    }
}

struct RetryThenOverflow {
    reject_at: usize,
    delay: Duration,
    calls: AtomicUsize,
}
impl ModelDriver for RetryThenOverflow {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if summarizer(&request) {
                return Ok(stream("short", usage(100.)));
            }
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                return Ok(stream("ok", usage(serialized(&request))));
            }
            if call == self.reject_at {
                return Err(context_too_long());
            }
            let mut error = context_too_long();
            if let HostError::Failed {
                model: Some(facts), ..
            } = &mut error
            {
                facts.kind = ModelFailureKind::ServerError;
                facts.retry_after = Some(self.delay);
                facts.status = Some(503);
                facts.provider_code = None;
            }
            Err(error)
        })
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_shares_the_attempt_and_wait_limits() {
    for (reject_at, seconds, attempts, compactions) in [(3, 1, 8, 1), (8, 1, 8, 0), (2, 300, 2, 0)]
    {
        let driver = Arc::new(RetryThenOverflow {
            reject_at,
            delay: Duration::from_secs(seconds),
            calls: Default::default(),
        });
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            Arc::new(IdentityContext),
            WINDOW,
            OUTPUT,
            SessionTools::None,
        )
        .await;
        let mut fed = Fed::new(session);
        assert_eq!(fed.feed(step(8_000)).await.ended, Some("completed"));
        let turn = fed.feed(step(8_000)).await;
        assert_eq!(turn.ended, Some("failed"), "{turn:?}");
        assert_eq!(
            driver.calls.load(Ordering::SeqCst) - 1,
            attempts,
            "shared conversation attempts at {reject_at}"
        );
        assert_eq!(turn.compactions, compactions);
        assert_eq!(turn.budgets.last(), Some(&Some(false)));
        let failure = turn.failures.last().unwrap();
        assert_eq!(usize::from(failure.attempts), attempts);
        if compactions == 0 {
            assert_eq!(failure.kind, ModelFailureKind::ContextTooLong);
            assert!(failure.waited_ms >= (reject_at as u64 - 1) * seconds * 1000);
        } else {
            assert_eq!(failure.kind, ModelFailureKind::ServerError);
            assert!(failure.waited_ms >= turn.failures[0].waited_ms + 4000);
        }
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn an_explicit_driver_budget_needs_a_policy() {
    let (agent, session) =
        session_without_a_policy(Arc::new(BudgetFailure(Default::default()))).await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("hello".into()).await;
    assert_eq!(turn.ended, Some("failed"));
    assert_eq!(turn.budgets, [Some(false)]);
    agent.close().await.unwrap();
}

struct RejectRecoveryPreparation(AtomicUsize);
impl PrepareContext for RejectRecoveryPreparation {
    fn prepare(
        &self,
        request: Arc<ModelRequest>,
        _: ContextSource,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        Box::pin(async move {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(request);
            }
            Err(HostError::Failed {
                kind: HostErrorKind::Other,
                message: "recovery preparation failed".into(),
                model: Some(Box::new(ModelFailureFacts::unknown(Some(
                    "private reason".into(),
                )))),
                presentation: None,
                budget: Some(ProviderOutputBudgetFacts {
                    input_tokens: 800.,
                    context_window: 1000.,
                    requested_max_tokens: 400.,
                    allowed_max_tokens: 200.,
                    ratio: 1.,
                }),
            })
        })
    }
}

#[tokio::test]
async fn a_failed_recovery_preparation_cannot_request_another_recovery() {
    let (agent, session) = session_with(
        Rejecting::new(0.),
        Strategy::Product,
        Arc::new(RejectRecoveryPreparation(Default::default())),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("hello".into()).await;
    assert_eq!(turn.ended, Some("failed"));
    assert_eq!(turn.budgets, [Some(true), Some(false)]);
    assert_eq!(turn.failures.len(), 1);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_leaves_room_for_a_retry_when_the_provider_window_is_smaller() {
    let driver = Rejecting::new(26_500.);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(BigSystem(90_000)),
        WINDOW,
        OUTPUT,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed(format!("head{}tail", step(5_000))).await;
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1);
    assert!(matches!(driver.summaries().as_slice(), [handover, chunk]
        if handover.tokens > 26_500. && chunk.tokens <= 26_500.));
    assert!(
        matches!(driver.counts().as_slice(), [first, retry] if *first > 26_500. && *retry <= 26_500.)
    );
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    let input = events
        .iter()
        .find(|e| matches!(e.kind, EventKind::InputMessage(_)))
        .unwrap();
    let retry = events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::ModelCall(data) => {
                Some(serde_json::to_string(&data.request.messages).unwrap())
            }
            _ => None,
        })
        .unwrap();
    assert!(
        retry.contains("head")
            && retry.contains("tail")
            && retry.contains(&format!("[input {}]", input.id))
    );
    agent.close().await.unwrap();
}

struct LongSummary;
impl ModelDriver for LongSummary {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let reply = if summarizer(&request) {
                super::product_summary::COMPLETE.replace("摘要", &"s".repeat(3_300))
            } else {
                "ok".into()
            };
            Ok(stream(&reply, usage(serialized(&request))))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_replaces_an_oversized_summary_to_keep_the_latest_request() {
    let (agent, session) = session_with(
        Arc::new(LongSummary),
        Strategy::Product,
        Arc::new(BigSystem(60_000)),
        32_000,
        16_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("u".repeat(7_200)).await;
    assert_eq!(turn.result, Some("completed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1);
    assert_eq!(turn.ended, Some("completed"));
    let messages = manual_compaction::projected(&fed.session, "main").await;
    let text = serde_json::to_string(&messages).unwrap();
    assert!(
        text.contains("Recall") && text.contains("uu") && text.contains("[input "),
        "{text}"
    );
    agent.close().await.unwrap();
}

#[derive(Default)]
struct FailingSummary {
    summaries: AtomicUsize,
    sent: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
}

impl ModelDriver for FailingSummary {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if summarizer(&request) {
                if self.summaries.fetch_add(1, Ordering::SeqCst) == 0 {
                    let text = super::product_summary::COMPLETE
                        .replace(
                            "User Rules\nNone.",
                            "User Rules\n- [R1] Preserve the format",
                        )
                        .replace("Approaches\nNone.", "Approaches\n- [F1] Copying failed");
                    return Ok(stream(&text, usage(1.)));
                }
                return Ok(stream("  ", usage(1.)));
            }
            let tokens = serialized(&request);
            self.sent.lock().unwrap().push(request);
            if tokens > 8_000. {
                return Err(context_too_long());
            }
            Ok(stream("resume here", usage(tokens)))
        })
    }
}

#[tokio::test]
async fn forced_fallback_keeps_previous_rules_recent_messages_and_replays_exactly() {
    let driver = Arc::new(FailingSummary::default());
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    assert_eq!(fed.feed(step(12_000)).await.completed_compactions, 1);
    for (size, rejected) in [(12_000, true), (26_000, false)] {
        let before = driver.sent.lock().unwrap().len();
        let turn = fed
            .feed(format!("keep-{size} {} end-{size}", step(size)))
            .await;
        assert_eq!(turn.ended, Some("completed"), "{turn:?}");
        assert_eq!(turn.compactions, 1);
        assert_eq!(turn.completed_compactions, 1);
        let sent = driver.sent.lock().unwrap();
        assert_eq!(sent.len() - before, 1 + usize::from(rejected));
        let text = serde_json::to_string(&sent.last().unwrap().messages).unwrap();
        for marker in [
            "[R1] Preserve the format",
            "[F1] Copying failed",
            "resume here",
            &format!("keep-{size}"),
            &format!("end-{size}"),
        ] {
            assert_eq!(text.matches(marker).count(), 1, "{marker}");
        }
    }
    let session = fed.session;
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.kind,
                EventKind::ContextCompaction(ContextCompactionData {
                    outcome: ContextCompactionResult::Completed { strategy, diagnostics, .. }, ..
                }) if strategy == "fallback" && diagnostics.strategy.kind == "fallback"
                    && diagnostics.model_call_count > 0
            ))
            .count(),
        2
    );
    let through = session.sequence("main").unwrap();
    let messages = manual_compaction::projected(&session, "main").await;
    let context = HistoryRenderer::default()
        .replay_context(session.line_of("main").unwrap().timeline(), through)
        .await
        .unwrap();
    let replay = dim_agent_capabilities::history::context_messages(
        &context,
        &project_context_history(&context).unwrap(),
    );
    assert_eq!(
        serde_json::to_vec(&replay).unwrap(),
        serde_json::to_vec(&messages).unwrap()
    );
    let child = session
        .branch(
            "main".into(),
            through,
            BranchOptions {
                prompt: "continue".into(),
                source: BranchSource::Host {
                    operation_id: "fork-fallback".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    session.idle(&child).await.unwrap();
    assert!(
        manual_compaction::projected(&session, &child)
            .await
            .starts_with(&messages)
    );
    let id = session.id().to_owned();
    session.close().await.unwrap();
    let restored = agent.restore_session(id, Default::default()).await.unwrap();
    assert_eq!(
        manual_compaction::projected(&restored, "main").await,
        messages
    );
    agent.close().await.unwrap();
}

#[tokio::test]
async fn forced_fallback_never_calls_a_provider_when_standing_rules_alone_exceed_budget() {
    for (system_bytes, output, tools) in [
        (80_000, 16_000, SessionTools::All),
        (96_001, 8_000, SessionTools::None),
    ] {
        let driver = Arc::new(FailingSummary::default());
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            Arc::new(BigSystem(system_bytes)),
            32_000,
            output,
            tools,
        )
        .await;
        let mut fed = Fed::new(session);
        let turn = fed.feed("hello".into()).await;
        assert_eq!(turn.ended, Some("failed"));
        assert!(
            turn.error.as_deref().unwrap().contains("systemPrompt"),
            "{turn:?}"
        );
        assert_eq!(turn.compactions, 1);
        assert_eq!(turn.completed_compactions, 0);
        assert_eq!(turn.budgets, [Some(false)]);
        let [failure] = turn.failures.as_slice() else {
            panic!("expected one terminal failure: {turn:?}");
        };
        assert_eq!(failure.kind, ModelFailureKind::ContextTooLong);
        assert_eq!((failure.attempts, failure.waited_ms), (0, 0));
        assert!(failure.reason.as_deref().unwrap().contains("systemPrompt"));
        assert_eq!(driver.summaries.load(Ordering::SeqCst), 0);
        assert!(driver.sent.lock().unwrap().is_empty());
        agent.close().await.unwrap();
    }
}

#[derive(Clone, Copy)]
enum SummaryAttempt {
    Reply,
    Reject(ModelFailureKind),
    Disconnect,
}

#[derive(Default)]
struct ShrinkRequest {
    summary: String,
    attempts: Vec<SummaryAttempt>,
    summaries: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
    sent: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
}

impl ModelDriver for ShrinkRequest {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if summarizer(&request) {
                let mut summaries = self.summaries.lock().unwrap();
                summaries.push(request);
                let call = summaries.len();
                let attempt = self.attempts.get(call - 1).or_else(|| self.attempts.last());
                let kind = match attempt {
                    None | Some(SummaryAttempt::Reply) => {
                        return Ok(stream(&self.summary, usage(1.)));
                    }
                    Some(SummaryAttempt::Reject(kind)) => *kind,
                    Some(SummaryAttempt::Disconnect) => ModelFailureKind::Network,
                };
                let error = HostError::Failed {
                    kind: HostErrorKind::Other,
                    message: format!("summary unavailable: {kind:?} on call {call}"),
                    budget: None,
                    presentation: None,
                    model: Some(Box::new(ModelFailureFacts {
                        kind,
                        retry_after: Some(Duration::ZERO),
                        ..ModelFailureFacts::unknown(None)
                    })),
                };
                if matches!(attempt, Some(SummaryAttempt::Disconnect)) {
                    return Ok(Box::pin(futures_util::stream::iter([
                        Ok(ModelChunk::Text("partial".into())),
                        Ok(ModelChunk::Usage(usage(1.))),
                        Err(error),
                    ])) as ModelStream);
                }
                return Err(error);
            }
            let mut sent = self.sent.lock().unwrap();
            sent.push(request);
            if sent.len() == 1 {
                return Ok(stream("previous reply", usage(1.)));
            }
            if sent.len() == 2 {
                return Err(context_too_long());
            }
            Ok(stream("done", usage(1.)))
        })
    }
}

fn seed_checkpoint(session: &Session, summary: &str, imported: Vec<Message>) {
    let line = session.line_of("main").unwrap();
    let timeline = line.timeline();
    let mut event =
        checkpoint_projection::completed("cut", summary, session.sequence("main").unwrap(), vec![]);
    if !imported.is_empty()
        && let EventKind::ContextCompaction(ContextCompactionData {
            outcome:
                ContextCompactionResult::Completed {
                    replacement,
                    diagnostics,
                    ..
                },
            ..
        }) = &mut event
    {
        *replacement = imported;
        diagnostics
            .strategy
            .details
            .insert("source".into(), "fixture".into());
        diagnostics
            .strategy
            .details
            .insert("tokenEstimateUnavailable".into(), true.into());
    }
    timeline
        .append(EventDraft::from(event).with_id("cut"))
        .unwrap();
}

#[tokio::test]
async fn fallback_shrinks_excerpts_before_any_previous_summary() {
    for prior in [false, true] {
        let driver = Arc::new(ShrinkRequest::default());
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            Arc::new(BigSystem(55_000)),
            32_000,
            8_000,
            SessionTools::None,
        )
        .await;
        let summary = format!(
            "{}only staging, import failed{}",
            "a".repeat(2_300),
            "b".repeat(2_300)
        );
        if prior {
            seed_checkpoint(&session, &summary, vec![]);
        }
        let mut fed = Fed::new(session);
        assert_eq!(fed.feed("go".into()).await.ended, Some("completed"));
        let turn = fed.feed(format!("head{}tail", "x".repeat(3_992))).await;
        assert_eq!(turn.ended, Some("completed"), "prior={prior}: {turn:?}");
        {
            let sent = driver.sent.lock().unwrap();
            assert_eq!(sent.len(), 3);
            let sent = &sent[1..];
            let measure =
                dim_agent_capabilities::context::model::window_facts(32_000, 8_000., &sent[0]);
            assert!(measure.count_tokens(&sent[1]) < measure.count_tokens(&sent[0]));
            let text = serde_json::to_string(&sent[1].messages).unwrap();
            let markers: [&str; 5] = [
                &format!("head{}", "x".repeat(1_496)),
                &format!("{}tail", "x".repeat(1_496)),
                "[input ",
                "previous reply",
                if prior { &summary } else { "no summary" },
            ];
            for marker in markers {
                assert!(
                    text.contains(marker),
                    "missing {} with prior={prior}",
                    &marker[..marker.len().min(20)]
                );
            }
        }
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_summary_leaves_the_imported_conversation_intact() {
    let driver = Arc::new(FailingSummary::default());
    driver.summaries.store(1, Ordering::SeqCst);
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    seed_checkpoint(
        &session,
        "import",
        vec![
            Message::text(Role::User, "Imported history"),
            Message::text(Role::User, "only staging"),
            Message::text(Role::Assistant, "import finished"),
        ],
    );
    let mut expected = manual_compaction::projected(&session, "main").await;
    let input = step(26_000);
    expected.push(Message::text(Role::User, &input));
    let mut fed = Fed::new(session);
    let turn = fed.feed(input).await;
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(turn.result, Some("failed"));
    assert_eq!(driver.summaries.load(Ordering::SeqCst), 2);
    assert!(driver.sent.lock().unwrap().is_empty());
    let projected = manual_compaction::projected(&fed.session, "main").await;
    assert_eq!(projected, expected);
    agent.close().await.unwrap();
}

struct RejectSetup {
    error: &'static str,
    fail_at: usize,
    resolutions: AtomicUsize,
    rejected: std::sync::Mutex<Option<Arc<ModelRequest>>>,
    credential: bool,
}

impl ResolveModelConnection for RejectSetup {
    fn resolve(
        &self,
        request: Arc<ModelRequest>,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ResolvedModelConnection> {
        Box::pin(async move {
            let mut resolved = Local.resolve(request.clone(), cancel).await?;
            if self.resolutions.fetch_add(1, Ordering::SeqCst) == self.fail_at {
                *self.rejected.lock().unwrap() = Some(request);
                if !self.credential {
                    return Err(HostError::failed(self.error));
                }
                resolved.recovery = Some(Arc::new(RejectCredential));
            }
            Ok(resolved)
        })
    }
}

struct RejectCredential;

impl RecoverModelConnection for RejectCredential {
    fn authorize_attempt<'a>(
        &'a self,
        _: &'a ModelRequest,
        _: CancellationToken,
    ) -> Option<HostFuture<'a, ()>> {
        Some(Box::pin(async {
            Err(HostError::failed("credential read failed"))
        }))
    }
    fn rejection(&self, _: &HostError, _: CredentialRecoveryPhase) -> CredentialRejection {
        unreachable!()
    }
    fn recover(&self, _: CancellationToken) -> HostFuture<'_, RecoveredModelConnection> {
        unreachable!()
    }
    fn finish_rejected(&self, _: CancellationToken) -> HostFuture<'_, ()> {
        unreachable!()
    }
}

#[tokio::test]
async fn fallback_never_replaces_history_after_a_connection_or_credential_error() {
    for (error, credential, fail_at) in [
        ("Model is unavailable", false, 0),
        ("database read failed", false, 0),
        ("credential read failed", true, 0),
        ("database read failed", false, 1),
    ] {
        let driver = Honest::new(0.);
        let resolver = Arc::new(RejectSetup {
            error,
            fail_at,
            credential,
            resolutions: AtomicUsize::new(0),
            rejected: Default::default(),
        });
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Connection(resolver.clone()),
            Arc::new(IdentityContext),
            32_000,
            8_000,
            SessionTools::None,
        )
        .await;
        let mut fed = Fed::new(session);
        let original = step(26_000);
        let turn = fed.feed(original.clone()).await;
        assert_eq!(turn.ended, Some("failed"), "{error}, {fail_at}: {turn:?}");
        assert_eq!(turn.completed_compactions, 0, "{error}, {fail_at}");
        assert_eq!(turn.compactions, 1, "{error} at {fail_at}: {turn:?}");
        assert!(turn.error.as_deref().unwrap().contains(error), "{turn:?}");
        assert!(driver.conversation().is_empty());
        assert_eq!(driver.calls.lock().unwrap().len(), fail_at);
        assert_eq!(resolver.resolutions.load(Ordering::SeqCst), fail_at + 1);
        let projected = manual_compaction::projected(&fed.session, "main").await;
        assert!(
            serde_json::to_string(&projected)
                .unwrap()
                .contains(&original)
        );
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_connection_failure_before_the_second_pass_discards_the_first_draft() {
    let driver = Arc::new(ShrinkRequest {
        summary: super::product_summary::COMPLETE.replace("摘要", &"S".repeat(21_000)),
        ..Default::default()
    });
    let resolver = Arc::new(RejectSetup {
        error: "connection configuration missing",
        fail_at: 1,
        credential: false,
        resolutions: AtomicUsize::new(0),
        rejected: Default::default(),
    });
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Connection(resolver.clone()),
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let original = step(13_000);
    assert_eq!(fed.feed(original.clone()).await.ended, Some("completed"));
    let latest = format!("latest request {}", step(3_000));
    let turn = fed.feed(latest.clone()).await;
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 0);
    assert!(turn.error.as_deref().unwrap().contains(resolver.error));
    let rejected = serde_json::to_string(&*resolver.rejected.lock().unwrap()).unwrap();
    assert!(rejected.contains("latest request") && rejected.contains("SSSS"));
    assert_eq!(resolver.resolutions.load(Ordering::SeqCst), 2);
    assert_eq!(driver.sent.lock().unwrap().len(), 2);
    let projected = manual_compaction::projected(&fed.session, "main").await;
    let text = serde_json::to_string(&projected).unwrap();
    assert!(text.contains(&original) && text.contains(&latest));
    agent.close().await.unwrap();
}

#[derive(Default)]
struct BodyLimit {
    reject_all_summaries: bool,
    summaries: std::sync::Mutex<Vec<String>>,
    conversations: std::sync::Mutex<Vec<String>>,
}

impl ModelDriver for BodyLimit {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let body = serde_json::to_string(&request).unwrap();
            if !summarizer(&request) {
                assert!(body.len() <= 70_000);
                self.conversations.lock().unwrap().push(body);
                return Ok(stream("done", usage(1.)));
            }
            let oversized = body.len() > 70_000;
            let has_rule = body.contains("only staging");
            self.summaries.lock().unwrap().push(body);
            if self.reject_all_summaries || oversized {
                let status = self.reject_all_summaries.then_some(413);
                return Err(HostError::Failed {
                    message: "body rejected".into(),
                    kind: if status.is_some() {
                        HostErrorKind::Http { status, code: None }
                    } else {
                        HostErrorKind::RequestTooLarge
                    },
                    budget: None,
                    model: Some(Box::new(ModelFailureFacts {
                        kind: ModelFailureKind::InvalidRequest,
                        status,
                        http_rejection: status.is_some(),
                        ..ModelFailureFacts::unknown(None)
                    })),
                    presentation: None,
                });
            }
            let summary = if has_rule {
                super::product_summary::COMPLETE.replace("摘要", "only staging")
            } else {
                super::product_summary::COMPLETE.into()
            };
            Ok(stream(&summary, usage(1.)))
        })
    }
}

#[tokio::test]
async fn a_local_body_limit_splits_the_summary_before_resuming_the_conversation() {
    let driver = Arc::new(BodyLimit::default());
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(BigSystem(5_000)),
        128_000,
        4_096,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let input = format!("{}only staging{}", "a".repeat(247_000), "b".repeat(247_000));
    let turn = fed.feed(input).await;
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1);
    {
        let calls = driver.summaries.lock().unwrap();
        assert!(
            (490_000..500_000).contains(&calls[0].len()),
            "{}",
            calls[0].len()
        );
        assert!(
            calls
                .iter()
                .any(|b| b.len() <= 70_000 && b.contains("only staging"))
        );
        assert!(calls.iter().filter(|b| b.len() > 70_000).count() <= 8);
        let sent = driver.conversations.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("only staging") && !sent[0].contains("no summary"));
    }
    agent.close().await.unwrap();
}

#[tokio::test]
async fn repeated_http_413_responses_exhaust_smaller_chunks_before_fallback() {
    let driver = Arc::new(BodyLimit {
        reject_all_summaries: true,
        ..Default::default()
    });
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(BigSystem(5_000)),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let turn = fed.feed("x".repeat(94_000)).await;
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1);
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    let (name, diagnostics) = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ContextCompaction(ContextCompactionData {
                outcome:
                    ContextCompactionResult::Completed {
                        strategy,
                        diagnostics,
                        ..
                    },
                ..
            }) => Some((strategy, diagnostics)),
            _ => None,
        })
        .unwrap();
    assert_eq!(name, "fallback");
    let error = diagnostics.strategy.details["summaryError"]
        .as_str()
        .unwrap();
    assert!(error.contains("minimum chunk size"), "{error}");
    {
        let calls = driver.summaries.lock().unwrap();
        assert_eq!(calls.len() as u64, diagnostics.model_call_count);
        assert!((2..=8).contains(&calls.len()));
        assert!(calls.windows(2).all(|pair| pair[1].len() < pair[0].len()));
        let sent = driver.conversations.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("no summary"));
    }
    agent.close().await.unwrap();
}

struct LargeSystemOnSecondTurn(AtomicUsize);

impl PrepareContext for LargeSystemOnSecondTurn {
    fn prepare(
        &self,
        request: Arc<ModelRequest>,
        source: ContextSource,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            IdentityContext.prepare(request, source, cancel)
        } else {
            BigSystem(95_960).prepare(request, source, cancel)
        }
    }
}

struct KeepLatest;

impl CompactionStrategy for KeepLatest {
    fn name(&self) -> &str {
        "keep-latest"
    }

    fn replacement_size(&self, model: &dyn ContextModel, budget: f64) -> f64 {
        Context::default().replacement_size(model, budget)
    }

    fn compact(
        &self,
        input: CompactionInput,
        cancel: CancellationToken,
    ) -> HostFuture<'_, StrategyOutcome> {
        let Some(cut) = input
            .cuts
            .iter()
            .rev()
            .find(|cut| cut.entry < input.history.len())
        else {
            return Skipping.compact(input, cancel);
        };
        let retain_from = cut.retain_from.clone();
        Box::pin(async move {
            Ok(StrategyOutcome::Completed {
                retain_from,
                replacement: vec![dim_agent_capabilities::history::summary_message("short")],
                diagnostics: StrategyDiagnostics {
                    model_usage: Some(usage(23.)),
                    ..test_diagnostics()
                },
            })
        })
    }
}

#[tokio::test]
async fn an_unfit_final_replacement_preserves_history_on_replay_and_reopen() {
    for imported in [false, true] {
        let driver = Arc::new(ShrinkRequest::default());
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Custom(Arc::new(KeepLatest)),
            Arc::new(LargeSystemOnSecondTurn(AtomicUsize::new(0))),
            32_000,
            8_000,
            SessionTools::None,
        )
        .await;
        if imported {
            seed_checkpoint(
                &session,
                "import",
                vec![
                    Message::text(Role::User, "Imported history"),
                    Message::text(Role::User, "only staging"),
                ],
            );
        }
        let mut fed = Fed::new(session);
        let warm = fed.feed("old request".repeat(4_000)).await;
        assert_eq!(warm.ended, Some("completed"), "{warm:?}");
        let mut expected = manual_compaction::projected(&fed.session, "main").await;
        expected.push(Message::text(Role::User, "continue"));
        let turn = fed.feed("continue".into()).await;
        assert_eq!(turn.ended, Some("failed"), "{turn:?}");
        assert_eq!(turn.completed_compactions, 0, "{turn:?}");
        assert_eq!(turn.compactions, 1, "{turn:?}");
        assert!(turn.error.as_deref().unwrap().contains("24000"), "{turn:?}");
        assert_eq!(driver.sent.lock().unwrap().len(), 1);
        let events = chain_events(&fed.session, "main", ..).await.unwrap();
        let diagnostics = events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ContextCompaction(ContextCompactionData {
                    outcome: ContextCompactionResult::Failed { diagnostics, .. },
                    ..
                }) => diagnostics.as_ref(),
                _ => None,
            })
            .unwrap();
        let tokens = diagnostics.estimated_output_tokens.unwrap();
        assert!(tokens > 24_000. && tokens < 32_000., "{tokens}");
        assert!(tokens < diagnostics.estimated_input_tokens);
        assert_eq!(diagnostics.entries_replaced, 0);
        assert_eq!(diagnostics.model_call_count, 1);
        assert_eq!(diagnostics.model_usage, Some(usage(23.)));
        let session = fed.session;
        assert_eq!(
            manual_compaction::projected(&session, "main").await,
            expected
        );
        let context = HistoryRenderer::default()
            .replay_context(
                session.line_of("main").unwrap().timeline(),
                session.sequence("main").unwrap(),
            )
            .await
            .unwrap();
        let replay = dim_agent_capabilities::history::context_messages(
            &context,
            &project_context_history(&context).unwrap(),
        );
        assert_eq!(
            serde_json::to_vec(&replay).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        let id = session.id().to_owned();
        session.close().await.unwrap();
        let restored = agent.restore_session(id, Default::default()).await.unwrap();
        assert_eq!(
            manual_compaction::projected(&restored, "main").await,
            expected
        );
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_credential_failure_during_forced_repair_stops_before_replacing_history() {
    let driver = Arc::new(ShrinkRequest {
        summary: "## Current Task\nship\n## Next Step\ntest".into(),
        ..Default::default()
    });
    let resolver = Arc::new(RejectSetup {
        error: "credential read failed",
        fail_at: 1,
        credential: true,
        resolutions: AtomicUsize::new(0),
        rejected: Default::default(),
    });
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Connection(resolver.clone()),
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    let original = step(26_000);
    let turn = fed.feed(original.clone()).await;
    let request = resolver.rejected.lock().unwrap().clone().unwrap();
    assert!(matches!(request.system.as_deref(),
        Some(SystemPrompt::Text(text)) if text.contains("Add only these missing sections")));
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(turn.result, Some("failed"));
    assert_eq!(turn.completed_compactions, 0);
    assert!(turn.error.as_deref().unwrap().contains(resolver.error));
    assert_eq!(resolver.resolutions.load(Ordering::SeqCst), 2);
    assert!(driver.sent.lock().unwrap().is_empty());
    assert_eq!(
        manual_compaction::projected(&fed.session, "main").await,
        [Message::text(Role::User, original)]
    );
    agent.close().await.unwrap();
}

#[tokio::test]
async fn forced_handover_checks_the_appended_request_before_publishing_and_reopening() {
    for imported in [false, true] {
        let driver = Arc::new(ShrinkRequest {
            summary: super::product_summary::COMPLETE.replace("摘要", &"S".repeat(20_000)),
            ..Default::default()
        });
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            appended_messages::append_to_request(80_000),
            32_000,
            8_000,
            SessionTools::None,
        )
        .await;
        if imported {
            seed_checkpoint(
                &session,
                "import",
                vec![Message::text(Role::User, "imported history")],
            );
        }
        let mut expected = manual_compaction::projected(&session, "main").await;
        let original = step(9_000);
        expected.push(Message::text(Role::User, &original));
        let mut fed = Fed::new(session);
        fed.seen = chain_events(&fed.session, "main", ..).await.unwrap().len();
        let turn = fed.feed(original).await.clone();
        assert_eq!(turn.compactions, 1, "{turn:?}");
        let session = fed.session;
        let summaries = driver.summaries.lock().unwrap().clone();
        assert_eq!(summaries.len(), 1, "{turn:?}");
        assert!(summaries[0].metadata.as_ref().unwrap().handover);
        assert!(
            !serde_json::to_string(&summaries[0])
                .unwrap()
                .contains("zzzz")
        );
        let events = chain_events(&session, "main", ..).await.unwrap();
        let outcome = events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::ContextCompaction(data) => Some(&data.outcome),
                _ => None,
            })
            .unwrap();
        let projected = manual_compaction::projected(&session, "main").await;
        let diagnostics = match outcome {
            ContextCompactionResult::Failed {
                diagnostics: Some(d),
                ..
            } if imported => {
                assert_eq!(turn.ended, Some("failed"));
                assert_eq!(projected, expected);
                assert_eq!(d.entries_replaced, 0);
                assert!(d.estimated_output_tokens.unwrap() > 24_000.);
                assert!(driver.sent.lock().unwrap().is_empty());
                d
            }
            ContextCompactionResult::Completed {
                strategy,
                diagnostics: d,
                ..
            } if !imported => {
                assert_eq!(turn.ended, Some("completed"));
                assert_eq!(strategy, "fallback");
                assert!(d.estimated_output_tokens.unwrap() <= 24_000.);
                let sent = driver.sent.lock().unwrap();
                assert_eq!(sent.len(), 1);
                assert!(serde_json::to_string(&sent[0]).unwrap().contains("zzzz"));
                d
            }
            _ => panic!("{turn:?} {outcome:?}"),
        };
        assert!(diagnostics.estimated_output_tokens.unwrap() < diagnostics.estimated_input_tokens);
        assert_eq!(diagnostics.model_call_count, 1);
        assert_eq!(diagnostics.model_usage, Some(usage(1.)));
        assert!(!serde_json::to_string(&projected).unwrap().contains("SSSS"));
        let id = session.id().to_owned();
        session.close().await.unwrap();
        let restored = agent.restore_session(id, Default::default()).await.unwrap();
        assert_eq!(
            manual_compaction::projected(&restored, "main").await,
            projected
        );
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn forced_handover_and_section_repair_stop_on_terminal_failures() {
    use ModelFailureKind::{AuthRejected, Network, QuotaExhausted, ServerError};
    for (from, kind, attempts) in [
        (0, Network, 8),
        (0, AuthRejected, 1),
        (0, QuotaExhausted, 1),
        (1, ServerError, 2),
    ] {
        let driver = Arc::new(ShrinkRequest {
            summary: "## Current Task\nship\n## Next Step\ntest".into(),
            attempts: if from == 0 {
                vec![SummaryAttempt::Reject(kind)]
            } else {
                vec![SummaryAttempt::Reply, SummaryAttempt::Reject(kind)]
            },
            ..Default::default()
        });
        let (agent, session) = session_with(
            driver.clone(),
            Strategy::Product,
            Arc::new(IdentityContext),
            32_000,
            8_000,
            SessionTools::None,
        )
        .await;
        let mut fed = Fed::new(session);
        assert_eq!(fed.feed(step(13_000)).await.ended, Some("completed"));
        let mut expected = manual_compaction::projected(&fed.session, "main").await;
        expected.push(Message::text(Role::User, "continue"));
        let turn = fed.feed("continue".into()).await;
        assert_eq!(turn.result, Some("failed"), "{kind:?} {turn:?}");
        assert_eq!(turn.ended, Some("failed"));
        assert!(
            turn.error
                .as_deref()
                .unwrap()
                .contains("summary unavailable")
        );
        assert_eq!(driver.sent.lock().unwrap().len(), 2);
        let summaries = driver.summaries.lock().unwrap().clone();
        assert_eq!(summaries.len(), attempts, "{kind:?}");
        if from == 1 {
            assert!(
                matches!(summaries[1].system.as_deref(), Some(SystemPrompt::Text(text)) if text.contains("Add only these missing sections"))
            );
        }
        assert!(
            summaries[..attempts - from].iter().all(|request| request
                .metadata
                .as_ref()
                .unwrap()
                .handover)
        );
        assert_eq!(
            manual_compaction::projected(&fed.session, "main").await,
            expected
        );
        let events = chain_events(&fed.session, "main", ..).await.unwrap();
        assert!(events.iter().any(|event| matches!(&event.kind,
            EventKind::ContextCompaction(ContextCompactionData {
                outcome: ContextCompactionResult::Failed { diagnostics: Some(d), .. }, ..
            }) if d.model_call_count == attempts as u64
                && d.model_usage == (from == 1).then(|| usage(1.))
        )));
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn forced_handover_and_chunks_share_usage_with_the_final_fallback() {
    let driver = Arc::new(ShrinkRequest::default());
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    assert_eq!(fed.feed(step(13_000)).await.ended, Some("completed"));
    let turn = fed.feed("continue".into()).await;
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    assert_eq!(turn.completed_compactions, 1);
    let summaries = driver.summaries.lock().unwrap().clone();
    let [handover, retry, chunk] = &summaries[..] else {
        panic!("{} summary calls", summaries.len())
    };
    assert!(handover.metadata.as_ref().unwrap().handover);
    assert!(retry.metadata.as_ref().unwrap().handover);
    assert!(
        serde_json::to_string(retry)
            .unwrap()
            .contains("summary text only")
    );
    assert!(
        serde_json::to_string(chunk)
            .unwrap()
            .contains("<transcript>")
    );
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    assert!(events.iter().any(|event| matches!(&event.kind,
        EventKind::ContextCompaction(ContextCompactionData {
            outcome: ContextCompactionResult::Completed { strategy, diagnostics: d, .. }, ..
        }) if strategy == "fallback" && d.model_call_count == 3
            && d.model_usage == Some(Usage {completion_tokens: 3., total_tokens: 6., ..usage(3.)})
    )));
    assert_eq!(driver.sent.lock().unwrap().len(), 3);
    agent.close().await.unwrap();
}

#[tokio::test]
async fn shared_budget_keeps_the_last_network_failure_after_an_empty_handover() {
    use SummaryAttempt::*;
    exhausted_summary(vec![Reply, Reject(ModelFailureKind::Network)], 1).await;
}

#[tokio::test]
async fn shared_budget_keeps_the_last_rate_limit_after_an_empty_handover() {
    use SummaryAttempt::*;
    exhausted_summary(vec![Reply, Reply, Reject(ModelFailureKind::RateLimited)], 2).await;
}

#[tokio::test]
async fn shared_budget_keeps_the_last_server_error_after_an_empty_handover() {
    use SummaryAttempt::*;
    exhausted_summary(vec![Reply, Reject(ModelFailureKind::ServerError)], 1).await;
}

#[tokio::test]
async fn shared_budget_keeps_the_last_stream_failure_and_partial_usage() {
    use SummaryAttempt::*;
    exhausted_summary(vec![Reply, Disconnect], 9).await;
}

#[tokio::test]
async fn shared_budget_keeps_the_last_network_failure_on_the_second_chunk() {
    use SummaryAttempt::*;
    let failed = Reject(ModelFailureKind::Network);
    exhausted_summary(vec![failed, failed, Reply, failed], 1).await;
}

async fn exhausted_summary(attempts: Vec<SummaryAttempt>, reports: u32) {
    let direct = matches!(attempts[0], SummaryAttempt::Reject(_));
    let kind = match attempts.last().unwrap() {
        SummaryAttempt::Reject(kind) => *kind,
        SummaryAttempt::Disconnect => ModelFailureKind::Network,
        SummaryAttempt::Reply => unreachable!(),
    };
    let driver = Arc::new(ShrinkRequest {
        summary: if direct {
            super::product_summary::COMPLETE.into()
        } else {
            String::new()
        },
        attempts,
        ..Default::default()
    });
    let (agent, session) = session_with(
        driver.clone(),
        Strategy::Product,
        Arc::new(IdentityContext),
        32_000,
        8_000,
        SessionTools::None,
    )
    .await;
    let mut fed = Fed::new(session);
    assert_eq!(fed.feed(step(13_000)).await.ended, Some("completed"));
    let input = if direct {
        step(16_000)
    } else {
        "continue".into()
    };
    let mut expected = manual_compaction::projected(&fed.session, "main").await;
    expected.push(Message::text(Role::User, &input));
    let turn = fed.feed(input).await;
    let calls = if direct { 10 } else { 9 };
    let summaries = driver.summaries.lock().unwrap().clone();
    assert_eq!(summaries.len(), calls, "{turn:?}");
    if direct {
        assert!(
            summaries[..3]
                .iter()
                .all(|r| r.messages == summaries[0].messages)
        );
        assert!(
            serde_json::to_string(&summaries[3])
                .unwrap()
                .contains("<earlier-summary>")
        );
    } else {
        assert!(
            summaries[..2]
                .iter()
                .all(|r| r.metadata.as_ref().unwrap().handover)
        );
        assert!(
            serde_json::to_string(&summaries[2])
                .unwrap()
                .contains("<transcript>")
        );
    }
    assert_eq!(turn.ended, Some("failed"), "{turn:?}");
    assert_eq!(turn.compactions, 1);
    assert_eq!(turn.completed_compactions, 0);
    assert_eq!(turn.budgets, [Some(true), Some(false)]);
    assert_eq!(driver.sent.lock().unwrap().len(), 2);
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    let (error, diagnostics) = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ContextCompaction(ContextCompactionData {
                outcome:
                    ContextCompactionResult::Failed {
                        error,
                        diagnostics: Some(d),
                    },
                ..
            }) => Some((error, d)),
            _ => None,
        })
        .expect("failed recovery");
    assert_eq!(
        error,
        &format!("summary unavailable: {kind:?} on call {calls}")
    );
    assert_eq!(diagnostics.model_call_count, calls as u64);
    let reports = f64::from(reports);
    assert_eq!(
        diagnostics.model_usage,
        Some(Usage {
            completion_tokens: reports,
            total_tokens: 2. * reports,
            ..usage(reports)
        })
    );
    assert_eq!(
        manual_compaction::projected(&fed.session, "main").await,
        expected
    );
    agent.close().await.unwrap();
}
