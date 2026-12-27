use super::*;
use crate::host_flows::{StoredImages, sent_parts, stored_png};
use dim_agent_capabilities::{
    context::model::ProductContextModel,
    context::summary_strategy::{
        ProductSummaryStrategyConfig, ProductSummaryStrategyPlugin, TargetRule,
    },
};

const WINDOW: u64 = 1_000_000;
const OUTPUT: u64 = 131_072;
const THRESHOLD: f64 = 782_035.2;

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

fn local_tokens(request: &ModelRequest) -> f64 {
    dim_agent_capabilities::context::model::window_facts(1, 1., request).count_tokens(request)
}

fn is_summarizer(request: &ModelRequest) -> bool {
    matches!(request.system.as_deref(),
        Some(SystemPrompt::Text(text)) if text.starts_with("You summarize a coding session"))
}

struct Doubling {
    reported: std::sync::Mutex<Vec<f64>>,
}
impl Doubling {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            reported: Default::default(),
        })
    }
    fn reported(&self) -> Vec<f64> {
        self.reported.lock().unwrap().clone()
    }
}
impl ModelDriver for Doubling {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let real = 2. * serde_json::to_vec(&request).unwrap().len() as f64 / 4.;
        if !is_summarizer(&request) {
            self.reported.lock().unwrap().push(real);
        }
        Box::pin(async move { Ok(stream("好", usage(real))) })
    }
}

struct Frugal;
impl ModelDriver for Frugal {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async { Ok(stream("好", usage(200.))) })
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

#[derive(Clone, Copy)]
struct Algorithm {
    name: &'static str,
    window: f64,
    output: f64,
}
impl Algorithm {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            window: 100_000.,
            output: 8_000.,
        }
    }
}
impl ContextModel for Algorithm {
    fn context_window(&self) -> f64 {
        self.window
    }
    fn output_tokens(&self) -> f64 {
        self.output
    }
    fn threshold_tokens(&self) -> f64 {
        76_000.
    }
    fn count_tokens(&self, request: &ModelRequest) -> f64 {
        let fixed = self.fixed(
            request.system.as_deref(),
            request.tools.as_deref().map(Vec::as_slice),
        );
        let messages =
            request
                .messages
                .iter()
                .fold(ContextContribution::default(), |total, message| {
                    let message = self.message(message);
                    ContextContribution {
                        serialized_bytes: total.serialized_bytes + message.serialized_bytes,
                        images: total.images + message.images,
                    }
                });
        self.estimate(ContextContribution {
            serialized_bytes: fixed.serialized_bytes + messages.serialized_bytes,
            images: fixed.images + messages.images,
        })
    }
    fn contribution_counter(&self) -> Option<&dyn ContextCounter> {
        Some(self)
    }
}
impl ContextCounter for Algorithm {
    fn algorithm(&self) -> &str {
        self.name
    }
    fn fixed(&self, _: Option<&SystemPrompt>, _: Option<&[ToolDefinition]>) -> ContextContribution {
        ContextContribution {
            serialized_bytes: 1,
            images: 0,
        }
    }
    fn message(&self, message: &Message) -> ContextContribution {
        ContextContribution {
            serialized_bytes: serde_json::to_vec(message).unwrap().len() as u64 + 1,
            images: 0,
        }
    }
    fn estimate(&self, contribution: ContextContribution) -> f64 {
        contribution.serialized_bytes.max(2) as f64
    }
}

struct Routing;
impl ResolveContextModel for Routing {
    fn resolve(
        &self,
        request: Arc<ModelRequest>,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        let name = algorithm_name(&request);
        Box::pin(async move { Ok(Arc::new(Algorithm::new(name)) as Arc<dyn ContextModel>) })
    }
}

fn algorithm_name(request: &ModelRequest) -> &'static str {
    match request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get("route"))
        .and_then(|route| route.as_str())
    {
        Some("b") => "test/counter-b",
        _ => "test/counter-a",
    }
}

fn algorithm_tokens(request: &ModelRequest) -> f64 {
    Algorithm::new(algorithm_name(request)).count_tokens(request)
}

#[derive(Clone, Copy)]
enum Edit {
    None,
    Same,
    MatchingTools,
    Once,
    Varied,
    RequestId,
    RecordWithFirstAppend,
    LargeOnce,
    LargeEveryTime,
    ExtensionOnce,
    MissingTurnInput,
    Third,
    FixedExtension,
    SampledRecording,
    SameWithExtension,
    ImagesOnce,
    Route(&'static [&'static str]),
}

struct Editing {
    edit: Edit,
    calls: AtomicUsize,
}
impl Editing {
    fn new(edit: Edit) -> Arc<Self> {
        Arc::new(Self {
            edit,
            calls: AtomicUsize::new(0),
        })
    }
}
const IMAGE_DATA: &str = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";

fn appended_image() -> Message {
    Message {
        role: Role::User,
        content: MessageContent::Parts(vec![MessagePart::Image {
            source: ImageSource {
                file_id: None,
                source_type: ImageSourceType::Base64,
                media_type: "image/png".into(),
                data: Some(IMAGE_DATA.into()),
                url: None,
            },
        }]),
        response_output: None,
    }
}
impl PrepareContext for Editing {
    fn prepare(
        &self,
        request: Arc<ModelRequest>,
        _: ContextSource,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut request = (*request).clone();
        match self.edit {
            Edit::None => {}
            Edit::Same => request
                .messages
                .push(Arc::new(Message::text(Role::User, "host context"))),
            Edit::MatchingTools => {
                request.tools = None;
                request.messages.push(Arc::new(Message::text(
                    Role::User,
                    "x".repeat(200 + call * 37),
                )));
            }
            Edit::MissingTurnInput => {
                request.metadata.as_mut().unwrap().turn_input = None;
                if call == 1 {
                    request
                        .messages
                        .push(Arc::new(Message::text(Role::User, "host context")));
                }
            }
            Edit::LargeEveryTime => request
                .messages
                .push(Arc::new(Message::text(Role::User, "z".repeat(24_000)))),
            Edit::LargeOnce | Edit::ExtensionOnce if call == 1 => {
                if matches!(self.edit, Edit::ExtensionOnce) {
                    request
                        .metadata
                        .get_or_insert_default()
                        .extensions
                        .insert("variant".into(), "other".into());
                }
                request
                    .messages
                    .push(Arc::new(Message::text(Role::User, "z".repeat(24_000))));
            }
            Edit::LargeOnce | Edit::ExtensionOnce => {}
            Edit::Third if call == 2 => request
                .messages
                .push(Arc::new(Message::text(Role::User, "host context"))),
            Edit::Third => {}
            Edit::Once if call == 1 => request
                .messages
                .push(Arc::new(Message::text(Role::User, "host context"))),
            Edit::Once => {}
            Edit::Varied => {
                request.messages.push(Arc::new(Message::text(
                    Role::User,
                    "x".repeat(200 + call * 37),
                )));
                if call == 2 {
                    request.messages.push(Arc::new(appended_image()));
                }
            }
            Edit::RecordWithFirstAppend | Edit::RequestId => {
                if matches!(self.edit, Edit::RecordWithFirstAppend) && call == 0 {
                    request
                        .messages
                        .push(Arc::new(Message::text(Role::User, "host context")));
                }
                request
                    .metadata
                    .get_or_insert_default()
                    .extensions
                    .insert("requestId".into(), format!("call-{call}").into());
            }
            Edit::SampledRecording => {
                let fields = &mut request.metadata.get_or_insert_default().extensions;
                fields.clear();
                for key in match call % 4 {
                    0 => &["project", "mode"][..],
                    1 => &["requestId", "project", "mode"],
                    2 => &["mode", "project", "requestId"],
                    _ => &["project", "requestId", "mode"],
                } {
                    let value = match *key {
                        "requestId" => format!("sample-{call}").into(),
                        "project" if call.is_multiple_of(2) => {
                            serde_json::json!({"name": "p", "id": 7})
                        }
                        "project" => serde_json::json!({"id": 7, "name": "p"}),
                        _ => "mode".into(),
                    };
                    fields.insert((*key).into(), value);
                }
            }
            Edit::FixedExtension => {
                request.metadata.get_or_insert_default().extensions.insert(
                    "variant".into(),
                    if call < 2 { "stable" } else { "changed" }.into(),
                );
            }
            Edit::SameWithExtension => {
                request
                    .messages
                    .push(Arc::new(Message::text(Role::User, "host context")));
                request
                    .metadata
                    .get_or_insert_default()
                    .extensions
                    .insert("variant".into(), "stable".into());
            }
            Edit::ImagesOnce if call == 1 => {
                for _ in 0..3 {
                    request.messages.push(Arc::new(appended_image()));
                }
            }
            Edit::ImagesOnce => {}
            Edit::Route(routes) => {
                let route = routes
                    .get(call)
                    .copied()
                    .unwrap_or_else(|| routes[routes.len() - 1]);
                request
                    .metadata
                    .get_or_insert_default()
                    .extensions
                    .insert("route".into(), route.into());
                request
                    .messages
                    .push(Arc::new(Message::text(Role::User, "host context")));
            }
        }
        Box::pin(async move { Ok(Arc::new(request)) })
    }
}

fn session_builder(
    edit: Edit,
    resolver: Arc<dyn ResolveContextModel>,
    window: u64,
    output: u64,
    store: Option<Arc<super::context_reads::CountContextReads>>,
    metadata: Option<RequestMetadata>,
) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    if let Some(store) = store {
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store));
    }
    builder
        .session_value(Arc::new(ToolHost::new(Arc::new(ImageTools {
            large: matches!(edit, Edit::MissingTurnInput),
        }))))
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Editing::new(edit))))
        .session_value(Arc::new(ContextModelHost(Some(resolver))));
    builder.require_feature(Feature::new("ProductSummaryStrategy").session(
        "ProductSummaryStrategy",
        move |names| {
            Ok(Box::new(ProductSummaryStrategyPlugin::new(
                names,
                ProductSummaryStrategyConfig {
                    target: matches!(edit, Edit::LargeEveryTime).then_some(TargetRule {
                        output_share: 1.,
                        input_share: 0.1,
                    }),
                    ..Default::default()
                },
            )?))
        },
    ));
    builder.require_feature(
        Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
            Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
        }),
    );
    defaults::install_with_prompt(
        &mut builder,
        Arc::new(EmptyPromptHost),
        Some(ConfigureUpdate {
            sources: Vec::new(),
            model: Some(selection(window, output, metadata)),
        }),
    );
    builder
}

fn selection(window: u64, output: u64, metadata: Option<RequestMetadata>) -> ModelSelection {
    let snapshot = serde_json::json!({
        "target": {"providerId": "local", "modelId": "small"},
        "capabilities": {"modalities": ["text"], "toolCalling": false, "streaming": true,
            "structuredOutput": false, "vision": false, "audio": false, "reasoning": false,
            "contextWindow": window, "maxOutputTokens": output}
    });
    let snapshot: ModelCapabilitySnapshot = serde_json::from_value(snapshot).unwrap();
    ModelSelection {
        provider_id: "local".into(),
        model_id: "small".into(),
        capability_snapshot: Some(snapshot),
        config: None,
        metadata,
    }
}

async fn start_agent(builder: AgentBuilder, driver: Arc<dyn ModelDriver>) -> MinimalHost {
    MinimalHost::start_with(&builder, |root, _| {
        root.provide(ModelHost(driver))?;
        root.provide(ProviderConnectionResolver(Arc::new(Local)))?;
        Ok(())
    })
    .await
    .unwrap()
}

async fn start(
    builder: AgentBuilder,
    driver: Arc<dyn ModelDriver>,
) -> (MinimalHost, dim_agent_runtime::Session) {
    let agent = start_agent(builder, driver).await;
    let session = agent
        .create_session(
            SessionConfig {
                tools: Some(vec!["echo".into()]),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    (agent, session)
}

async fn session_with(
    edit: Edit,
    driver: Arc<dyn ModelDriver>,
    window: u64,
    output: u64,
) -> (MinimalHost, dim_agent_runtime::Session) {
    let builder = session_builder(
        edit,
        Arc::new(ProductContextModel),
        window,
        output,
        None,
        None,
    );
    start(builder, driver).await
}

#[derive(Clone, Debug, Default)]
struct Turn {
    budget: Option<ContextBudgetData>,
    usage: Option<f64>,
    local: Option<f64>,
    tail: Option<String>,
    appended: usize,
    start: Option<CompactionTrigger>,
    result: Option<&'static str>,
    ended: Option<&'static str>,
    error: Option<String>,
}
impl Turn {
    fn from_with(tail: &[Arc<AgentEvent>], local: fn(&ModelRequest) -> f64) -> Self {
        let mut turn = Self::default();
        for event in tail {
            match &event.kind {
                EventKind::ContextBudget(data) => turn.budget = Some(data.clone()),
                EventKind::ModelUsage(data) => turn.usage = Some(data.usage.prompt_tokens),
                EventKind::ModelCall(data) => {
                    turn.local = Some(local(&data.request));
                    turn.tail =
                        data.request
                            .messages
                            .last()
                            .and_then(|message| match &message.content {
                                MessageContent::Text(text) => Some(text.clone()),
                                _ => None,
                            });
                    turn.appended = data
                        .request
                        .messages
                        .iter()
                        .rev()
                        .take_while(|message| {
                            matches!(&message.content, MessageContent::Text(text) if text == "host context")
                        })
                        .count();
                }
                EventKind::ContextCompactionStart(data) => turn.start = Some(data.trigger),
                EventKind::ContextCompaction(data) => {
                    turn.result = Some(match &data.outcome {
                        ContextCompactionResult::Completed { .. } => "completed",
                        ContextCompactionResult::Failed { .. } => "failed",
                        ContextCompactionResult::Skipped { .. } => "skipped",
                        ContextCompactionResult::Cancelled { .. } => "cancelled",
                    });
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
    fn source(&self) -> BaselineSource {
        self.budget
            .as_ref()
            .expect("the turn reports a context budget")
            .baseline_source
    }
    fn estimate(&self) -> f64 {
        self.budget
            .as_ref()
            .expect("the turn reports a context budget")
            .estimated_input_tokens
    }
}

struct Fed {
    session: dim_agent_runtime::Session,
    turns: Vec<Turn>,
    seen: usize,
    local: fn(&ModelRequest) -> f64,
}
impl Fed {
    fn new(session: dim_agent_runtime::Session) -> Self {
        Self::new_with(session, local_tokens)
    }
    fn new_with(session: dim_agent_runtime::Session, local: fn(&ModelRequest) -> f64) -> Self {
        Self {
            session,
            turns: Vec::new(),
            seen: 0,
            local,
        }
    }
    async fn feed(&mut self, text: String) -> &Turn {
        self.feed_input(InputMessageData::text(text, Some(InputMode::Queue)))
            .await
    }
    async fn feed_input(&mut self, input: InputMessageData) -> &Turn {
        self.session.input(input, "main").await.unwrap();
        self.session.idle("main").await.unwrap();
        let events = chain_events(&self.session, "main", ..).await.unwrap();
        self.turns
            .push(Turn::from_with(&events[self.seen..], self.local));
        self.seen = events.len();
        self.turns.last().unwrap()
    }
    async fn usage(&self) -> dim_agent_capabilities::context::preparation::ContextUsage {
        self.session
            .line("main")
            .unwrap()
            .service::<dim_agent_capabilities::context::preparation::ContextPreparation>()
            .unwrap()
            .usage()
            .await
            .unwrap()
    }
}

fn text(index: usize) -> String {
    format!("turn-{index} {}", "x".repeat(2_000))
}

fn printed(turns: &[Turn]) {
    for (index, turn) in turns.iter().enumerate() {
        println!(
            "turn {index}: estimate={:?} source={:?} delta={:?} baseline={:?} start={:?} result={:?} ended={:?} local={:?} usage={:?}",
            turn.budget
                .as_ref()
                .map(|budget| budget.estimated_input_tokens.round()),
            turn.budget.as_ref().map(|budget| budget.baseline_source),
            turn.budget.as_ref().and_then(|budget| budget.delta_tokens),
            turn.budget
                .as_ref()
                .and_then(|budget| budget.baseline_prompt_tokens),
            turn.start,
            turn.result,
            turn.ended,
            turn.local,
            turn.usage
        );
    }
}

fn assert_provider_delta(turns: &[Turn], index: usize) {
    assert_provider_delta_from(&turns[index - 1], &turns[index], index);
}

fn assert_provider_delta_from(previous: &Turn, turn: &Turn, index: usize) {
    let budget = turn
        .budget
        .as_ref()
        .expect("the turn reports a context budget");
    assert_eq!(
        budget.baseline_source,
        BaselineSource::ProviderBaseline,
        "turn {index} uses the reported usage: {budget:?}"
    );
    let reported = previous.usage.expect("the previous request reports usage");
    assert_eq!(
        budget.baseline_prompt_tokens,
        Some(reported),
        "turn {index} starts from the retained usage"
    );
    let local = turn.local.expect("the request is recorded");
    let previous_local = previous.local.expect("the previous request is recorded");
    assert_eq!(
        budget.delta_tokens,
        Some(local - previous_local),
        "turn {index} adds the local difference including appended messages: {budget:?}"
    );
    assert_eq!(
        budget.estimated_input_tokens,
        reported + local - previous_local,
        "turn {index} is the reported usage plus the local difference: {budget:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_adds_nothing_keeps_the_provider_baseline() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::None, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..5 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_always_appends_the_same_message_keeps_the_provider_baseline() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::Same, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..5 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    assert_eq!(
        fed.turns[0].estimate(),
        fed.turns[0].local.expect("the first request is recorded"),
        "the first request estimates its whole local value including the appended message"
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_messages_of_a_request_that_matches_the_configuration_are_counted() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::MatchingTools, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..5 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_that_appends_different_lengths_counts_each_one() {
    let driver = Doubling::new();
    let (agent, session) = image_session(Edit::Varied, driver.clone(), Images::Count(3)).await;
    let mut fed = Fed::new(session);
    for index in 0..5 {
        fed.feed(text(index)).await;
    }
    printed(&fed.turns);
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    for index in [1, 2, 4] {
        assert_provider_delta(&fed.turns, index);
    }
    let correction = |t: &Turn| t.usage.unwrap() - t.local.unwrap();
    assert!(correction(&fed.turns[2]) > 0.);
    assert!(correction(&fed.turns[2]) < correction(&fed.turns[1]));
    assert_provider_delta_from(&fed.turns[1], &fed.turns[3], 3);
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_single_append_still_advances_the_baseline() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::Once, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..5 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ],
        "the request after the append uses the usage of the appended request, not the one before it"
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_id_that_changes_every_request_keeps_the_provider_baseline() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::RequestId, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..4 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fixed_extension_keeps_the_provider_baseline_until_it_changes() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::FixedExtension, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..4 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline
        ],
        "the same extension keeps the baseline; a changed value starts a new one"
    );
    assert_provider_delta(&fed.turns, 1);
    assert_provider_delta(&fed.turns, 3);
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::FullEstimate,
        "an idle read cannot know the extensions of the next request"
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_messages_and_a_fixed_extension_are_counted_together() {
    let driver = Doubling::new();
    let (agent, session) =
        session_with(Edit::SameWithExtension, driver.clone(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for index in 0..4 {
        fed.feed(text(index)).await;
    }
    let sources: Vec<_> = fed.turns.iter().map(Turn::source).collect();
    assert_eq!(
        sources,
        [
            BaselineSource::FullEstimate,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline,
            BaselineSource::ProviderBaseline
        ]
    );
    for index in 1..fed.turns.len() {
        assert_provider_delta(&fed.turns, index);
    }
    agent.close().await.unwrap();
}

enum Images {
    TextOnly,
    Count(u32),
    Bytes,
}

async fn image_session(
    edit: Edit,
    driver: Arc<dyn ModelDriver>,
    images: Images,
) -> (MinimalHost, dim_agent_runtime::Session) {
    let mut builder = session_builder(
        edit,
        Arc::new(ProductContextModel),
        100_000,
        8_000,
        None,
        None,
    );
    let files = Arc::new(StoredImages::default());
    builder.process_value(Arc::new(SessionFiles(files.clone())));
    let (agent, session) = start(builder, driver).await;
    let (max_images, max_request_bytes) = match images {
        Images::TextOnly => (0, 0),
        Images::Count(limit) => (limit, 0),
        Images::Bytes => (0, 4_000_000),
    };
    let stored = if matches!(images, Images::Bytes) {
        &[("history.png", 825_000), ("large.png", 2_250_000)][..]
    } else {
        &[("history.png", 3)][..]
    };
    for &(name, size) in stored {
        files
            .put(
                session.id().into(),
                name.into(),
                vec![1; size],
                CancellationToken::new(),
            )
            .await
            .unwrap();
    }
    let mut model = selection(
        100_000,
        8_000,
        Some(RequestMetadata {
            session_id: Some(session.id().into()),
            ..Default::default()
        }),
    );
    if !matches!(images, Images::TextOnly) {
        let capabilities = &mut model.capability_snapshot.as_mut().unwrap().capabilities;
        capabilities.vision = true;
        capabilities.modalities.push("image".into());
        capabilities.input_limits = Some(ModelInputLimits {
            max_images: std::num::NonZeroU32::new(max_images),
            max_request_bytes: std::num::NonZeroU32::new(max_request_bytes),
        });
    }
    session
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(model),
            ..Default::default()
        })
        .await
        .unwrap();
    (agent, session)
}

#[derive(Default)]
struct RoutedCount {
    sent: std::sync::Mutex<Vec<Vec<String>>>,
    extra_per_image: f64,
}
impl ModelDriver for RoutedCount {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let mut count = local_tokens(&request);
        if !is_summarizer(&request) {
            let parts: Vec<_> = sent_parts(&request)
                .into_iter()
                .filter(|part| part.starts_with("image:") || part.starts_with("img:"))
                .collect();
            count += self.extra_per_image
                * parts
                    .iter()
                    .filter(|part| part.starts_with("image:"))
                    .count() as f64;
            self.sent.lock().unwrap().push(parts);
        }
        Box::pin(async move { Ok(stream("好", usage(count))) })
    }
}

fn history_images(bytes: usize) -> InputMessageData {
    let mut input = InputMessageData::text("x".repeat(bytes), Some(InputMode::Queue));
    let image = ContentBlock::Image {
        source: stored_png("history.png"),
    };
    input
        .user
        .as_mut()
        .unwrap()
        .content
        .extend(std::iter::repeat_n(image, 3));
    input
}

async fn check_replaced_images(images: Images, expected: f64) {
    let text_only = matches!(images, Images::TextOnly);
    let driver = Arc::new(RoutedCount::default());
    let (agent, session) = image_session(Edit::ImagesOnce, driver.clone(), images).await;
    let mut fed = Fed::new(session);
    if text_only {
        fed.feed("x".repeat(128_000)).await;
    } else {
        fed.feed_input(history_images(108_800)).await;
    }
    fed.feed("x".repeat(120_000)).await;
    fed.feed("x".repeat(64_000)).await;
    printed(&fed.turns);
    let sent = driver.sent.lock().unwrap().clone();
    println!("routed: {sent:?}");
    assert!(sent[1][..3].iter().all(|part| part.starts_with("img:")));
    if text_only {
        assert_eq!(sent[1].len(), 3);
    } else {
        assert_eq!(sent[0], ["image:image/png"; 3]);
        assert_eq!(sent[1][3..], ["image:image/png"; 3]);
    }
    let previous = &fed.turns[1];
    let third = &fed.turns[2];
    assert!(previous.local.unwrap() - previous.usage.unwrap() > 4_700.);
    assert_eq!(third.start, Some(CompactionTrigger::Threshold));
    assert_eq!(
        third.budget.as_ref().unwrap().baseline_prompt_tokens,
        fed.turns[0].usage
    );
    assert_eq!(third.result, Some("completed"));
    assert_eq!(third.estimate(), expected);
    let mismatched = previous.usage.unwrap() + third.estimate() - previous.local.unwrap();
    println!("mismatched={mismatched}, corrected={}", third.estimate());
    assert!(mismatched > 0. && mismatched < 76_000.);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_images_sent_as_text_do_not_delay_compaction() {
    check_replaced_images(Images::TextOnly, 79_273.25).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_images_displacing_history_do_not_delay_compaction() {
    check_replaced_images(Images::Count(3), 79_272.5).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_images_with_resolved_history_keep_the_usage() {
    let driver = Arc::new(RoutedCount {
        extra_per_image: 50.,
        ..Default::default()
    });
    let (agent, session) = image_session(Edit::ImagesOnce, driver.clone(), Images::Count(7)).await;
    let mut fed = Fed::new(session);
    fed.feed_input(history_images(2_000)).await;
    fed.feed(text(1)).await;
    fed.feed(text(2)).await;
    assert_eq!(driver.sent.lock().unwrap()[1], ["image:image/png"; 6]);
    assert_provider_delta(&fed.turns, 2);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_append_ignores_a_discount_on_history_images() {
    for edit in [Edit::None, Edit::Same] {
        let (agent, session) =
            image_session(edit, Arc::new(RoutedCount::default()), Images::TextOnly).await;
        let mut fed = Fed::new(session);
        fed.feed_input(history_images(2_000)).await;
        fed.feed(text(1)).await;
        fed.feed(text(2)).await;
        for index in 1..=2 {
            let previous = &fed.turns[index - 1];
            assert!(previous.local.unwrap() - previous.usage.unwrap() > 4_700.);
            if matches!(edit, Edit::None) {
                assert_provider_delta(&fed.turns, index);
            } else {
                assert_eq!(fed.turns[index].source(), BaselineSource::FullEstimate);
                assert_eq!(fed.turns[index].estimate(), fed.turns[index].local.unwrap());
            }
        }
        agent.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shrinking_append_keeps_the_earlier_baseline() {
    let (agent, session) =
        image_session(Edit::ImagesOnce, Arc::new(Frugal), Images::Count(3)).await;
    let mut fed = Fed::new(session);
    for index in 0..4 {
        fed.feed(text(index)).await;
    }
    printed(&fed.turns);
    let [first, appended, next, _] = fed.turns.as_slice() else {
        unreachable!()
    };
    assert!(appended.local.unwrap() - first.local.unwrap() >= 4_800.);
    assert_eq!(appended.source(), BaselineSource::FullEstimate);
    assert_eq!(appended.estimate(), appended.local.unwrap());
    let budget = appended.budget.as_ref().unwrap();
    assert_eq!(budget.baseline_prompt_tokens, None);
    assert_eq!(budget.delta_tokens, None);
    assert_eq!(next.ended, Some("completed"));
    assert!(appended.usage.unwrap() + next.local.unwrap() - appended.local.unwrap() <= 0.);
    assert_provider_delta_from(first, next, 2);
    assert_provider_delta(&fed.turns, 3);
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appended_messages_compact_before_the_provider_window() {
    let driver = Doubling::new();
    let (agent, session) = session_with(Edit::Same, driver.clone(), WINDOW, OUTPUT).await;
    let mut fed = Fed::new(session);
    let mut start = None;
    for index in 0..30 {
        let turn = fed
            .feed(format!(
                "turn-{index} {}",
                "压缩上下文".repeat(100_000 / 15)
            ))
            .await;
        if turn.start.is_some() {
            start = Some(fed.turns.len() - 1);
            break;
        }
        assert_ne!(turn.ended, Some("failed"), "{turn:?}");
    }
    let start = start.expect("the calibrated session compacts");
    assert_eq!(fed.turns[start].source(), BaselineSource::ProviderBaseline);
    assert_eq!(fed.turns[start].start, Some(CompactionTrigger::Threshold));
    assert_eq!(fed.turns[start].result, Some("completed"));
    assert_eq!(
        fed.turns[start].tail.as_deref(),
        Some("host context"),
        "the compacting request ends with the host message"
    );
    assert_eq!(
        fed.turns[start].appended, 1,
        "the compacting request carries exactly one appended message"
    );
    assert!(
        fed.turns[start].estimate() >= THRESHOLD,
        "the trigger is at the shaped threshold: {start}"
    );
    assert!(
        start + 1 < 20,
        "compaction starts before the request that used to be rejected: turn {}",
        start + 1
    );
    let largest = driver.reported().into_iter().fold(0., f64::max);
    assert!(
        largest < WINDOW as f64,
        "every request stayed inside the declared window: {largest}"
    );
    assert!(
        !fed.turns.iter().any(|turn| turn.ended == Some("failed")),
        "no request was rejected"
    );

    fed.feed("after compaction".into()).await;
    fed.feed("after compaction again".into()).await;
    assert_eq!(
        fed.turns[start + 2].source(),
        BaselineSource::ProviderBaseline,
        "the calibration resumes after the compaction"
    );
    println!(
        "compaction at turn {}, estimate {:.0}, largest provider prompt {largest:.0}",
        start + 1,
        fed.turns[start].estimate()
    );
    printed(&fed.turns);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_with_another_counter_algorithm_still_sends_and_recovers() {
    let driver = Doubling::new();
    let metadata: RequestMetadata =
        serde_json::from_value(serde_json::json!({"route": "a"})).unwrap();
    let builder = session_builder(
        Edit::Route(&["b", "b", "a", "a"]),
        Arc::new(Routing),
        100_000,
        8_000,
        None,
        Some(metadata),
    );
    let (agent, session) = start(builder, driver).await;
    let mut fed = Fed::new_with(session, algorithm_tokens);
    for index in 0..4 {
        fed.feed(format!("turn-{index}")).await;
    }
    printed(&fed.turns);
    for turn in &fed.turns[..3] {
        assert_eq!(
            turn.ended,
            Some("completed"),
            "a request with another counter still reaches the provider: {turn:?}"
        );
        assert_eq!(
            turn.source(),
            BaselineSource::FullEstimate,
            "the other counter skips calibration without failing: {turn:?}"
        );
    }
    assert_eq!(
        fed.turns[0].estimate(),
        fed.turns[0].local.expect("the first request is recorded"),
        "the first mismatched request is counted locally as a whole"
    );
    assert_provider_delta(&fed.turns, 3);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_counter_algorithm_in_the_middle_keeps_the_earlier_baseline() {
    let driver = Doubling::new();
    let metadata: RequestMetadata =
        serde_json::from_value(serde_json::json!({"route": "a"})).unwrap();
    let builder = session_builder(
        Edit::Route(&["a", "b", "a"]),
        Arc::new(Routing),
        100_000,
        8_000,
        None,
        Some(metadata),
    );
    let (agent, session) = start(builder, driver).await;
    let mut fed = Fed::new_with(session, algorithm_tokens);
    for index in 0..3 {
        fed.feed(text(index)).await;
    }
    printed(&fed.turns);
    assert_eq!(fed.turns[0].source(), BaselineSource::FullEstimate);
    assert_eq!(fed.turns[1].ended, Some("completed"));
    assert_eq!(
        fed.turns[1].source(),
        BaselineSource::FullEstimate,
        "the request counted by another algorithm uses its own local estimate"
    );
    let budget = fed.turns[2]
        .budget
        .as_ref()
        .expect("the third request reports a budget");
    assert_eq!(
        budget.baseline_source,
        BaselineSource::ProviderBaseline,
        "the third request goes back to the reported usage: {budget:?}"
    );
    assert_eq!(
        budget.baseline_prompt_tokens,
        Some(fed.turns[0].usage.expect("the first request reports usage")),
        "the third request keeps the first reported usage across the other algorithm"
    );
    assert_eq!(
        budget.delta_tokens,
        Some(
            fed.turns[2].local.expect("the third request is recorded")
                - fed.turns[0].local.expect("the first request is recorded")
        ),
        "the local difference skips the other algorithm's request"
    );
    assert_eq!(
        budget.estimated_input_tokens,
        fed.turns[0].usage.unwrap() + fed.turns[2].local.unwrap() - fed.turns[0].local.unwrap()
    );
    assert!(
        fed.turns[1].usage.is_some(),
        "the other algorithm's provider usage is still observed"
    );
    assert_ne!(
        fed.turns[1].usage,
        Some(budget.baseline_prompt_tokens.unwrap()),
        "the other algorithm's usage never becomes the baseline"
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_fixed_recording_id_uses_the_saved_provider_usage() {
    let driver = Doubling::new();
    let store = Arc::new(super::context_reads::CountContextReads::default());
    let metadata: RequestMetadata =
        serde_json::from_value(serde_json::json!({"requestId": "fixed-call"})).unwrap();
    let builder = session_builder(
        Edit::None,
        Arc::new(ProductContextModel),
        100_000,
        8_000,
        Some(store.clone()),
        Some(metadata.clone()),
    );
    let (agent, session) = start(builder, driver.clone()).await;
    let id = session.id().to_owned();
    let mut fed = Fed::new(session);
    for index in 0..3 {
        fed.feed(text(index)).await;
    }
    printed(&fed.turns);
    assert_eq!(fed.turns[0].source(), BaselineSource::FullEstimate);
    assert_provider_delta(&fed.turns, 1);
    assert_provider_delta(&fed.turns, 2);
    let before = fed.turns[2].usage.expect("the third request reports usage");
    assert_eq!(
        fed.usage().await.baseline_source,
        BaselineSource::ProviderBaseline
    );
    agent.close().await.unwrap();

    let builder = session_builder(
        Edit::None,
        Arc::new(ProductContextModel),
        100_000,
        8_000,
        Some(store),
        Some(metadata),
    );
    let agent = start_agent(builder, driver).await;
    let session = agent
        .restore_session(id, RestoreSessionOptions::default())
        .await
        .unwrap();
    let mut fed = Fed::new(session);
    let restored = fed.feed("restored".into()).await.clone();
    printed(std::slice::from_ref(&restored));
    assert_eq!(restored.ended, Some("completed"), "{restored:?}");
    assert_eq!(
        restored.source(),
        BaselineSource::ProviderBaseline,
        "a fixed recording id in the configuration keeps the saved baseline after restore: {restored:?}"
    );
    let budget = restored
        .budget
        .as_ref()
        .expect("the restored request reports a budget");
    assert_eq!(
        budget.baseline_prompt_tokens,
        Some(before),
        "the reported usage from before the restore is still the baseline"
    );
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_after_a_mismatched_counter_initializes_on_the_first_matching_request() {
    let store = Arc::new(super::context_reads::CountContextReads::default());
    let builder = |route| {
        session_builder(
            Edit::Route(route),
            Arc::new(Routing),
            100_000,
            8_000,
            Some(store.clone()),
            Some(serde_json::from_value(serde_json::json!({"route": "a"})).unwrap()),
        )
    };
    let (agent, session) = start(builder(&["b"]), Doubling::new()).await;
    let id = session.id().to_owned();
    let mut fed = Fed::new_with(session, algorithm_tokens);
    assert_eq!(fed.feed(text(0)).await.ended, Some("completed"));
    agent.close().await.unwrap();

    let agent = start_agent(builder(&["a"]), Doubling::new()).await;
    let session = agent.restore_session(id, Default::default()).await.unwrap();
    let mut fed = Fed::new_with(session, algorithm_tokens);
    assert_eq!(
        fed.feed(text(1)).await.source(),
        BaselineSource::FullEstimate
    );
    fed.feed(text(2)).await;
    assert_provider_delta(&fed.turns, 1);
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sampled_recording_and_reordered_extensions_keep_the_baseline() {
    for metadata in [
        None,
        Some(
            serde_json::from_str(
                r#"{"requestId":"fixed","project":{"name":"p","id":7},"mode":"mode"}"#,
            )
            .unwrap(),
        ),
    ] {
        let builder = session_builder(
            Edit::SampledRecording,
            Arc::new(ProductContextModel),
            100_000,
            8_000,
            None,
            metadata,
        );
        let (agent, session) = start(builder, Doubling::new()).await;
        let mut fed = Fed::new(session);
        for index in 0..5 {
            fed.feed(text(index)).await;
            if index > 0 {
                assert_provider_delta(&fed.turns, index);
            }
        }
        agent.close().await.unwrap();
    }
}

async fn fork(session: &Session, parent: &str, cut: u64) -> String {
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    let child = session
        .branch(
            parent.into(),
            cut,
            BranchOptions {
                prompt: "child".into(),
                source: BranchSource::Host {
                    operation_id: format!("fork-{parent}"),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    session.idle(&child).await.unwrap();
    child
}

async fn configure_branch(session: &Session, branch: &str) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
    session
        .line(branch)
        .unwrap()
        .service::<Prompt>()
        .unwrap()
        .configure(PromptConfigure {
            model: Some(selection(100_000, 8_000, None)),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn branch_usage(session: &Session, branch: &str) -> f64 {
    use dim_agent_capabilities::context::preparation::ContextPreparation;
    let usage = session
        .line(branch)
        .unwrap()
        .service::<ContextPreparation>()
        .unwrap()
        .usage()
        .await
        .unwrap();
    assert_eq!(usage.baseline_source, BaselineSource::ProviderBaseline);
    usage.estimated_input_tokens
}

async fn branch_turn(session: &Session, branch: &str, index: usize) -> Turn {
    let through = session.sequence(branch).unwrap();
    session
        .submit(text(index), InputMode::Queue, branch)
        .await
        .unwrap();
    session.idle(branch).await.unwrap();
    let events = dim_agent_runtime::testing::branch_events(session, branch, through + 1..)
        .await
        .unwrap();
    let turn = Turn::from_with(&events, local_tokens);
    assert_eq!(turn.ended, Some("completed"), "{turn:?}");
    turn
}

async fn restored_child(edit: Edit, cut_at_zero: bool) {
    let store = Arc::new(super::context_reads::CountContextReads::default());
    let builder = || {
        session_builder(
            edit,
            Arc::new(ProductContextModel),
            100_000,
            8_000,
            Some(store.clone()),
            None,
        )
    };
    let (agent, session) = start(builder(), Doubling::new()).await;
    let id = session.id().to_owned();
    let cut = if cut_at_zero {
        0
    } else {
        session.sequence("main").unwrap()
    };
    branch_turn(&session, "main", 0).await;
    let child = fork(&session, "main", cut).await;
    configure_branch(&session, &child).await;
    let first = branch_turn(&session, &child, 1).await;
    let second = branch_turn(&session, &child, 2).await;
    let before = branch_usage(&session, &child).await;
    let events = dim_agent_runtime::testing::branch_events(&session, &child, ..)
        .await
        .unwrap();
    let initial = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::Extension(data) if data.key() == "context-usage/recovered" => {
                Some(data.data())
            }
            _ => None,
        })
        .expect("the child saves its initial history");
    assert_eq!(
        initial["current"]["totals"]["last_entry"]["at"]["branch"],
        initial["initialized"]["branch"]
    );
    agent.close().await.unwrap();

    let agent = start_agent(builder(), Doubling::new()).await;
    let session = agent.restore_session(id, Default::default()).await.unwrap();
    assert_eq!(branch_usage(&session, &child).await, before);
    let third = branch_turn(&session, &child, 3).await;
    let turns = [first, second, third];
    assert_provider_delta(&turns, 1);
    assert_provider_delta(&turns, 2);
    if cut_at_zero {
        let descendant = fork(&session, &child, session.sequence(&child).unwrap()).await;
        branch_turn(&session, &descendant, 4).await;
        branch_usage(&session, &descendant).await;
    }
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_cut_child_restores_usage_and_continues() {
    restored_child(Edit::None, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_cut_child_with_appends_restores_usage_and_continues() {
    restored_child(Edit::Same, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_positive_cut_child_with_appends_restores_usage_and_continues() {
    restored_child(Edit::Same, false).await;
}

struct Metered;
impl ModelDriver for Metered {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let mut count = local_tokens(&request) + 100.;
        for message in &request.messages {
            if let MessageContent::Text(text) = &message.content {
                if text.starts_with('z') {
                    count -= serde_json::to_vec(message).unwrap().len() as f64 / 4. * 0.75;
                }
                if text.starts_with('x') {
                    count -= text.len() as f64 / 20.;
                }
                if text.starts_with('y') {
                    count += text.len() as f64 / 12.;
                }
            }
        }
        Box::pin(async move { Ok(stream("好", usage(count.round()))) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_id_keeps_both_directions_of_ordinary_usage_correction() {
    for edit in [Edit::None, Edit::RequestId, Edit::RecordWithFirstAppend] {
        let (agent, session) = session_with(edit, Arc::new(Metered), 100_000, 8_000).await;
        let mut fed = Fed::new(session);
        fed.feed("a".repeat(128_000)).await;
        fed.feed("x".repeat(120_000)).await;
        fed.feed("y".repeat(64_000)).await;
        printed(&fed.turns);
        assert!(fed.turns[0].usage.unwrap() > fed.turns[0].local.unwrap());
        assert!(fed.turns[1].usage.unwrap() < fed.turns[1].local.unwrap());
        if matches!(edit, Edit::RecordWithFirstAppend) {
            assert!(fed.turns[2].estimate() >= 73_373.);
        } else {
            assert_eq!(
                fed.turns.iter().map(Turn::estimate).collect::<Vec<_>>(),
                [33_245.25, 63_359., 73_373.]
            );
            assert_provider_delta(&fed.turns, 1);
            assert_provider_delta(&fed.turns, 2);
        }
        assert_eq!(fed.turns[2].start, None);
        agent.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discounted_text_does_not_delay_compaction_after_the_append_disappears() {
    let (agent, session) = session_with(Edit::LargeOnce, Arc::new(Metered), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for bytes in [128_000, 120_000, 64_000] {
        fed.feed("a".repeat(bytes)).await;
    }
    printed(&fed.turns);
    assert!(fed.turns[1].usage.unwrap() < fed.turns[1].local.unwrap());
    assert_eq!(fed.turns[2].estimate(), 79_373.);
    assert_eq!(fed.turns[2].result, Some("completed"));
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_with_different_extensions_preserves_a_positive_correction() {
    let (agent, session) = session_with(Edit::ExtensionOnce, Doubling::new(), 100_000, 8_000).await;
    let mut fed = Fed::new(session);
    for bytes in [100_000, 40_000, 80_000] {
        fed.feed("a".repeat(bytes)).await;
    }
    printed(&fed.turns);
    let [first, second, third] = fed.turns.as_slice() else {
        unreachable!()
    };
    assert_eq!(second.source(), BaselineSource::FullEstimate);
    assert!(
        second.usage.unwrap() - second.local.unwrap() > first.usage.unwrap() - first.local.unwrap()
    );
    assert_eq!(
        third.budget.as_ref().unwrap().baseline_prompt_tokens,
        first.usage
    );
    assert!(third.estimate() >= 76_000.);
    assert_eq!(third.result, Some("completed"));
    agent.close().await.unwrap();
}

struct ImageTools {
    large: bool,
}
impl ToolDriver for ImageTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        MockTools.definitions()
    }
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let result = if call.id == "call-0" {
            let mut result = ToolResult::text("");
            let (name, n) = if self.large {
                ("large.png", 1)
            } else {
                ("history.png", 3)
            };
            result.content = ToolContent::Blocks(vec![
                ToolContentBlock::Image {
                    source: stored_png(name)
                };
                n
            ]);
            result
        } else {
            ToolResult::text("x".repeat(152_000))
        };
        Box::pin(async move { Ok(result) })
    }
}

struct ImageCalls {
    calls: AtomicUsize,
    tools: usize,
}
impl ModelDriver for ImageCalls {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let count = local_tokens(&request);
        if is_summarizer(&request) {
            return Box::pin(async { Ok(stream("summary", usage(200.))) });
        }
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        if index >= self.tools {
            return Box::pin(async move { Ok(stream("好", usage(count))) });
        }
        let call = ToolCall {
            id: format!("call-{index}"),
            name: "echo".into(),
            input: JsonObject::from_iter([("text".into(), "ok".into())]),
        };
        let chunks = vec![
            Ok(ModelChunk::MessageStart {
                message_id: "reply".into(),
            }),
            Ok(ModelChunk::ToolStart {
                id: call.id.clone(),
                name: call.name.clone(),
            }),
            Ok(ModelChunk::ToolUse(call)),
            Ok(ModelChunk::Usage(usage(count))),
            Ok(ModelChunk::MessageStop {
                message_id: "reply".into(),
                reason: ModelStopReason::ToolUse,
            }),
        ];
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

async fn byte_limit(edit: Edit, expected: f64) {
    let missing = matches!(edit, Edit::MissingTurnInput);
    let driver = Arc::new(ImageCalls {
        calls: AtomicUsize::new(0),
        tools: if missing { 2 } else { 1 },
    });
    let (agent, session) = image_session(edit, driver, Images::Bytes).await;
    let mut fed = Fed::new(session);
    if missing {
        fed.feed_input(history_images(128_000)).await;
    } else {
        let mut input = InputMessageData::text("x".repeat(128_000), Some(InputMode::Queue));
        input
            .user
            .as_mut()
            .unwrap()
            .content
            .push(ContentBlock::Image {
                source: stored_png("large.png"),
            });
        fed.feed_input(input).await;
        fed.feed("x".repeat(154_000)).await;
    }
    printed(&fed.turns);
    let last = fed.turns.last().unwrap();
    println!("expected={expected} estimate={}", last.estimate());
    assert_eq!(last.estimate(), expected);
    assert_eq!(
        last.start,
        (expected >= 76_000.).then_some(CompactionTrigger::Threshold)
    );
    assert_eq!(last.result, (expected >= 76_000.).then_some("completed"));
    agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_appended_every_time_keeps_the_local_floor_when_image_priority_changes() {
    byte_limit(Edit::Same, 78_185.75).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_appended_after_a_tool_does_not_lower_the_next_estimate() {
    byte_limit(Edit::Once, 78_175.75).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_append_cannot_reuse_a_negative_correction() {
    byte_limit(Edit::Third, 78_185.75).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_turn_input_does_not_delay_compaction_after_an_append() {
    byte_limit(Edit::MissingTurnInput, 77_693.5).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_appends_image_priority_keeps_the_ordinary_correction() {
    byte_limit(Edit::None, 73_409.5).await;
}

struct RevisedUsage;
impl ModelDriver for RevisedUsage {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let count = local_tokens(&request);
        Box::pin(async move {
            Ok(Box::pin(
                stream("好", usage(count + 500.)).chain(futures_util::stream::iter([
                    Ok(ModelChunk::Usage(usage(count + 2_000.))),
                    Ok(ModelChunk::Usage(usage(count + 100.))),
                ])),
            ) as ModelStream)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_appended_requests_keep_the_highest_report_for_the_same_call() {
    for (edit, correction) in [(Edit::None, 100.), (Edit::Same, 2_000.)] {
        let (agent, session) = session_with(edit, Arc::new(RevisedUsage), 100_000, 8_000).await;
        let mut fed = Fed::new(session);
        fed.feed(text(0)).await;
        fed.feed(text(1)).await;
        printed(&fed.turns);
        assert_eq!(fed.turns[0].usage, Some(fed.turns[0].local.unwrap() + 100.));
        assert_eq!(
            fed.turns[1].estimate(),
            fed.turns[1].local.unwrap() + correction
        );
        agent.close().await.unwrap();
    }
}

struct LimitedProvider;
impl ModelDriver for LimitedProvider {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let count = local_tokens(&request);
        Box::pin(async move {
            if is_summarizer(&request) {
                return Ok(stream("summary", usage(count)));
            }
            if count > 36_000. {
                return Err(HostError::Failed {
                    message: "Context too long".into(),
                    kind: HostErrorKind::Http {
                        status: Some(400),
                        code: None,
                    },
                    model: Some(Box::new(ModelFailureFacts {
                        kind: ModelFailureKind::ContextTooLong,
                        http_rejection: true,
                        ..ModelFailureFacts::unknown(None)
                    })),
                    budget: None,
                    presentation: None,
                });
            }
            Ok(stream("好", usage(count + 2_000.)))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overflow_recovery_counts_the_append_and_resends_it_once() {
    let (agent, session) = session_with(
        Edit::LargeEveryTime,
        Arc::new(LimitedProvider),
        100_000,
        8_000,
    )
    .await;
    let mut fed = Fed::new(session);
    for _ in 0..3 {
        assert_eq!(fed.feed("x".repeat(32_000)).await.ended, Some("completed"));
    }
    let before = fed.seen;
    let recovered = fed.feed("x".repeat(32_000)).await;
    assert_eq!(recovered.ended, Some("completed"), "{recovered:?}");
    assert_eq!(
        recovered.start,
        Some(CompactionTrigger::ProviderOutputBudgetExhausted)
    );
    assert_eq!(recovered.result, Some("completed"));
    let events = chain_events(&fed.session, "main", ..).await.unwrap();
    let mut calls = Vec::new();
    let mut budgets = Vec::new();
    let mut compactions = Vec::new();
    for event in &events[before..] {
        match &event.kind {
            EventKind::ModelCall(call) => calls.push(&call.request),
            EventKind::ContextBudget(budget) => budgets.push(budget),
            EventKind::ContextCompaction(data) => compactions.push(&data.outcome),
            _ => {}
        }
    }
    assert_eq!(calls.len(), 2);
    let suffix = Message::text(Role::User, "z".repeat(24_000));
    for request in &calls {
        assert!(
            request
                .messages
                .last()
                .is_some_and(|m| m.as_ref() == &suffix)
        );
        assert_eq!(
            request
                .messages
                .iter()
                .filter(|m| m.as_ref() == &suffix)
                .count(),
            1
        );
    }
    let rejected = local_tokens(calls[0]);
    let resent = local_tokens(calls[1]);
    assert!(rejected > 36_000. && resent <= 36_000.);
    assert_eq!(budgets.len(), 2);
    for budget in budgets {
        assert_eq!(budget.baseline_source, BaselineSource::ProviderBaseline);
        assert_eq!(budget.baseline_prompt_tokens, fed.turns[0].usage);
        assert_eq!(budget.estimated_input_tokens, rejected + 2_000.);
    }
    let [ContextCompactionResult::Completed { diagnostics, .. }] = compactions.as_slice() else {
        panic!("expected exactly one completed compaction");
    };
    let target = diagnostics.strategy.details["targetTokens"]
        .as_f64()
        .unwrap();
    assert_eq!(target, (rejected / 1_000.).floor() * 100.);
    assert_eq!(diagnostics.estimated_output_tokens, Some(resent));
    println!("rejected={rejected}, target={target}, resent={resent}");
    let next = fed.feed("next".into()).await;
    assert_eq!(next.start, None);
    assert_eq!(next.source(), BaselineSource::FullEstimate);
    assert_eq!(next.estimate(), next.local.unwrap());
    printed(&fed.turns);
    agent.close().await.unwrap();
}

struct InterleavedUsage {
    calls: AtomicUsize,
    prompt: std::sync::Mutex<Option<Arc<dim_agent_capabilities::prompt::Prompt>>>,
    reports: [f64; 2],
}

impl ModelDriver for InterleavedUsage {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        if is_summarizer(&request) || self.calls.fetch_add(1, Ordering::SeqCst) != 1 {
            return Box::pin(
                async move { Ok(stream("好", usage(local_tokens(&request) + 1_000.))) },
            );
        }
        let prompt = self.prompt.lock().unwrap().take();
        let [first, last] = self.reports;
        Box::pin(async move {
            let revision = futures_util::stream::once(async move {
                if let Some(prompt) = prompt {
                    let metadata = RequestMetadata {
                        trace_id: Some("updated".into()),
                        ..Default::default()
                    };
                    let outcome = prompt
                        .configure(dim_agent_capabilities::prompt::PromptConfigure {
                            model: Some(selection(100_000, 8_000, Some(metadata))),
                            ..Default::default()
                        })
                        .await
                        .unwrap();
                    assert_eq!(outcome, ConfigureOutcome::Adopted);
                }
                Ok(ModelChunk::Usage(usage(last)))
            });
            Ok(Box::pin(stream("好", usage(first)).chain(revision)) as ModelStream)
        })
    }
}

enum TraceChange {
    None,
    Update,
    UpdateThenRestore,
}

async fn revised_estimate(edit: Edit, change: TraceChange, reports: [f64; 2], bytes: usize) -> f64 {
    let store = Arc::new(super::context_reads::CountContextReads::default());
    let builder = || {
        session_builder(
            edit,
            Arc::new(ProductContextModel),
            100_000,
            8_000,
            Some(store.clone()),
            None,
        )
    };
    let driver = Arc::new(InterleavedUsage {
        calls: AtomicUsize::new(0),
        prompt: Default::default(),
        reports,
    });
    let (mut agent, session) = start(builder(), driver.clone()).await;
    if !matches!(change, TraceChange::None) {
        *driver.prompt.lock().unwrap() = Some(session.line("main").unwrap().service().unwrap());
    }
    let mut fed = Fed::new(session);
    fed.feed("a".repeat(128_000)).await;
    let second = fed.feed("a".repeat(120_000)).await;
    assert_eq!(second.usage, Some(reports[1]));
    if matches!(change, TraceChange::UpdateThenRestore) {
        let id = fed.session.id().to_owned();
        agent.close().await.unwrap();
        agent = start_agent(builder(), driver).await;
        fed.session = agent
            .restore_session(id, RestoreSessionOptions::default())
            .await
            .unwrap();
    }
    fed.feed("a".repeat(bytes)).await;
    printed(&fed.turns);
    agent.close().await.unwrap();
    let third = &fed.turns[2];
    println!("third estimate={}", third.estimate());
    assert_eq!(third.result, Some("completed"));
    assert_eq!(
        third.budget.as_ref().unwrap().baseline_prompt_tokens,
        Some(reports[0])
    );
    third.estimate()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_trace_update_keeps_the_appended_report() {
    let reports = [71_266.25, 64_766.25];
    let control = revised_estimate(Edit::LargeOnce, TraceChange::None, reports, 64_000).await;
    let updated = revised_estimate(Edit::LargeOnce, TraceChange::Update, reports, 64_000).await;
    assert_eq!(updated, control);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_trace_update_keeps_the_larger_positive_correction() {
    let reports = [71_266., 69_366.];
    let control = revised_estimate(Edit::LargeOnce, TraceChange::None, reports, 48_000).await;
    let updated = revised_estimate(Edit::LargeOnce, TraceChange::Update, reports, 48_000).await;
    assert_eq!(updated, control);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_trace_update_preserves_the_appended_report_after_restore() {
    let restored = revised_estimate(
        Edit::LargeOnce,
        TraceChange::UpdateThenRestore,
        [71_266.25, 64_766.25],
        64_000,
    )
    .await;
    assert_eq!(restored, 81_273.25);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_trace_update_keeps_the_higher_report_without_an_append() {
    revised_estimate(
        Edit::None,
        TraceChange::Update,
        [71_266.25, 64_766.25],
        64_000,
    )
    .await;
}
