use crate::{
    context::preparation::{ContextOpError, ContextUsage as UsageRead},
    host::{ContextContribution as Contribution, ContextModel, ContextModelHost, HostError},
    tool_registry::ToolRegistry,
};
use dim_agent_runtime::{
    AgentError, BranchLifecycle, BranchPhase, CAPABILITY_RELOADING, Dispatcher, Names, QueryFilter,
    QueryOperand, QueryOrder, QueryOrderKey, QueryOutput, QueryPage, QueryPick, QuerySelect,
    QuerySpec, QueryValue, Result, Timeline, TimelineQuery, TimelineQueryDirection,
    TimelineQueryScope,
};
use dim_agent_types::*;
use futures_util::FutureExt;
use rutis::{
    Ctx,
    host::{BoxFuture, CtxHost, DynPlugin, Effect, Key as ServiceKey, TypeKey},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    num::NonZeroU64,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{Notify, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

mod legacy;
mod numeric;
mod sources;
use numeric::{Entry, Numeric, NumericResult, Summary};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct Estimate {
    pub input: f64,
    pub source: BaselineSource,
    pub baseline: Option<f64>,
    pub delta: Option<f64>,
}

#[derive(Clone)]
pub(crate) struct UsageEvidence {
    base: sources::RequestBase,
    estimate: Estimate,
    limits: Limits,
    replays: bool,
    replay_ratio: f64,
    pub boundary: Option<LastEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LastEntry {
    at: Key,
    #[serde(deserialize_with = "Option::<String>::deserialize")]
    pub id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedEstimate {
    estimate: Estimate,
    algorithm: Option<String>,
    replays: bool,
    limits: Limits,
}

impl PreparedEstimate {
    pub(crate) fn new(estimate: Estimate, model: &dyn ContextModel) -> Self {
        Self {
            estimate,
            algorithm: model
                .contribution_counter()
                .map(|counter| counter.algorithm().to_owned()),
            replays: model
                .contribution_counter()
                .is_some_and(|counter| counter.replays_provider_output()),
            limits: Limits {
                window: model.context_window(),
                output: model.output_tokens(),
                threshold: model.threshold_tokens(),
            },
        }
    }

    pub(crate) fn budget_facts(&self) -> ProviderOutputBudgetFacts {
        ProviderOutputBudgetFacts {
            input_tokens: self.estimate.input,
            context_window: self.limits.window,
            requested_max_tokens: self.limits.output,
            allowed_max_tokens: 0.,
            ratio: 1.,
        }
    }

    pub(crate) fn estimate(&self, model: &dyn ContextModel) -> Option<Estimate> {
        (self.algorithm.is_some()
            && self.algorithm.as_deref()
                == model
                    .contribution_counter()
                    .map(|counter| counter.algorithm())
            && self.replays
                == model
                    .contribution_counter()
                    .is_some_and(|counter| counter.replays_provider_output())
            && self.limits
                == (Limits {
                    window: model.context_window(),
                    output: model.output_tokens(),
                    threshold: model.threshold_tokens(),
                }))
        .then(|| self.estimate.clone())
    }
}

impl UsageEvidence {
    pub(crate) fn estimate(&self, model: &dyn ContextModel) -> Option<Estimate> {
        (model
            .contribution_counter()
            .is_some_and(|counter| counter.algorithm() == self.base.algorithm)
            && model
                .contribution_counter()
                .is_some_and(|counter| counter.replays_provider_output() == self.replays)
            && self.limits
                == (Limits {
                    window: model.context_window(),
                    output: model.output_tokens(),
                    threshold: model.threshold_tokens(),
                }))
        .then(|| self.estimate.clone())
    }

    pub(crate) fn replay_ratio(&self) -> f64 {
        self.replay_ratio
    }
}

const RESULT: &str = "context-usage/recovered";
const SCHEMA: &str = "context-usage/v6";
const COVERED: &str = "context-usage/covered";
const SOURCES: &[&str] = &[
    "context/configured",
    "input/consumed",
    "step/model-output-end",
    "step/tool-result",
    "context/compaction",
    "model/usage",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Key {
    branch: u32,
    sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    window: f64,
    output: f64,
    threshold: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterConfiguration {
    event_id: String,
    request_identity: String,
    #[serde(default)]
    control_identity: Option<String>,
    #[serde(default)]
    configured_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    replays_provider_output: bool,
    algorithm: String,
    fixed: Contribution,
    limits: Limits,
}

impl CounterConfiguration {
    fn identity(&self) -> Result<String> {
        fingerprint(&(
            &self.request_identity,
            &self.limits,
            self.replays_provider_output,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum Configuration {
    Ready { counter: Box<CounterConfiguration> },
    Unsupported { event_id: String },
    Unavailable { event_id: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Compression {
    event_id: String,
    cut: Key,
    removed: Contribution,
    replacement: Contribution,
    #[serde(default, skip_serializing_if = "zero")]
    removed_replay_bytes: u64,
    #[serde(default, skip_serializing_if = "zero")]
    replacement_replay_bytes: u64,
    #[serde(default)]
    removed_messages: Option<u64>,
    #[serde(default)]
    replacement_messages: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Calibration {
    request_id: String,
    request_at: Key,
    anchor_at: Key,
    configuration: String,
    compression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_identity: Option<String>,
    local: f64,
    prompt_tokens: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    epoch: String,
    branches: Vec<String>,
    initialized: Key,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_result: Option<String>,
    current: Option<NumericResult>,
}

impl State {
    fn key(&self, position: &TimelinePosition) -> Result<Key> {
        let branch = self
            .branches
            .iter()
            .position(|branch| *branch == position.branch_id)
            .ok_or_else(|| fault("source is outside the numeric branch chain"))?;
        Ok(Key {
            branch: branch as u32,
            sequence: position.sequence,
        })
    }

    fn at(&self, sequence: u64) -> Key {
        Key {
            branch: self.branches.len() as u32 - 1,
            sequence,
        }
    }

    fn summary(&self) -> Summary {
        self.current
            .as_ref()
            .map_or_else(Summary::default, |root| root.totals.clone())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovered {
    schema: String,
    source_through: u64,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Covered {
    schema: String,
    result_id: String,
    source_through: u64,
}

struct Machine {
    state: State,
    source_through: u64,
    result: u64,
    result_id: Option<String>,
    saved_through: u64,
    relevant_through: u64,
    model: Option<Arc<dyn ContextModel>>,
    unavailable: Option<HostError>,
    needs_history: bool,
    empty: (Contribution, f64),
    numeric: Numeric,
}

#[derive(Clone, Default)]
struct Progress {
    state: Option<Arc<State>>,
    covered: u64,
    relevant_through: u64,
    saved_through: u64,
    unavailable: Option<HostError>,
    needs_history: bool,
    model: Option<Arc<dyn ContextModel>>,
    error: Option<AgentError>,
}

pub(crate) struct ContextUsage {
    timeline: Arc<Timeline>,
    resolver: Arc<ContextModelHost>,
    registry: Arc<ToolRegistry>,
    dynamic_fixed: Mutex<Option<DynamicFixed>>,
    dispatcher: Arc<Dispatcher>,
    branch: Arc<BranchLifecycle>,
    wanted: AtomicU64,
    handoff: AtomicU64,
    wake: Notify,
    progress: watch::Sender<Progress>,
    tasks: TaskTracker,
    cancel: CancellationToken,
    errors: Mutex<Vec<AgentError>>,
    association: Mutex<Association>,
    initial_history: Mutex<Option<InitialHistory>>,
}

pub(crate) struct InitialHistory {
    machine: Machine,
    summary: Summary,
}

#[derive(Clone)]
struct DynamicFixed {
    configuration: String,
    versions: String,
    identity: String,
    fixed: Contribution,
}

#[derive(Default)]
struct Association {
    prepared: Option<PreparedSource>,
    call: Option<Arc<CallSource>>,
    measurements: std::collections::BTreeMap<u64, Arc<CallSource>>,
}

struct RequestCalibration {
    appended: bool,
    configuration: String,
    compression: Option<String>,
    request_identity: Option<String>,
    algorithm: String,
    local: f64,
}

struct PreparedSource {
    request_id: String,
    through: u64,
    request: std::sync::Weak<ModelRequest>,
    configuration: Option<PromptReference>,
    prompt: Option<PromptReference>,
    calibration: RequestCalibration,
}

struct CallSource {
    request_id: String,
    source: TimelinePosition,
    anchor: TimelinePosition,
    calibration: RequestCalibration,
}

fn fault(message: impl Into<String>) -> AgentError {
    AgentError::fault("ContextUsage", message)
}

fn add(left: Contribution, right: Contribution) -> Result<Contribution> {
    Ok(Contribution {
        serialized_bytes: left
            .serialized_bytes
            .checked_add(right.serialized_bytes)
            .ok_or_else(|| fault("numeric byte contribution overflow"))?,
        images: left
            .images
            .checked_add(right.images)
            .ok_or_else(|| fault("numeric image contribution overflow"))?,
    })
}

fn subtract(left: Contribution, right: Contribution) -> Result<Contribution> {
    Ok(Contribution {
        serialized_bytes: left
            .serialized_bytes
            .checked_sub(right.serialized_bytes)
            .ok_or_else(|| fault("numeric byte prefix exceeds its total"))?,
        images: left
            .images
            .checked_sub(right.images)
            .ok_or_else(|| fault("numeric image prefix exceeds its total"))?,
    })
}

fn total(summary: &Summary, replays: bool) -> Result<Contribution> {
    let mut messages = match &summary.compression {
        Some(compression) => add(
            subtract(summary.ordinary, compression.removed)?,
            compression.replacement,
        )?,
        None => summary.ordinary,
    };
    if replays {
        messages.serialized_bytes = messages
            .serialized_bytes
            .checked_add(replay_bytes(summary)?)
            .ok_or_else(|| fault("numeric byte total overflow"))?;
    }
    match &summary.configuration {
        Some(Configuration::Ready { counter }) => add(counter.fixed, messages),
        _ => Ok(messages),
    }
}

fn replay_bytes(summary: &Summary) -> Result<u64> {
    match &summary.compression {
        Some(compression) => summary
            .replay_bytes
            .checked_sub(compression.removed_replay_bytes)
            .and_then(|value| value.checked_add(compression.replacement_replay_bytes))
            .ok_or_else(|| fault("numeric replay prefix exceeds its total")),
        None => Ok(summary.replay_bytes),
    }
}

fn zero(value: &u64) -> bool {
    *value == 0
}

fn fingerprint<T: Serialize>(value: &T) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).map_err(|error| fault(error.to_string()))?;
    Ok(format!("{:x}", hash.finalize()))
}

const REQUEST_ID_EXTENSION: &str = "requestId";

fn own_extensions(request: &ModelRequest) -> Option<JsonObject> {
    let extensions = request
        .metadata
        .as_ref()
        .map(|metadata| metadata.extensions.clone())?;
    (!extensions.is_empty()).then_some(extensions)
}

fn substituted_extensions(request: &ModelRequest, source: &ModelRequest) -> Option<JsonObject> {
    let mut actual = own_extensions(request).unwrap_or_default();
    actual.remove(REQUEST_ID_EXTENSION);
    let mut extensions = JsonObject::new();
    if let Some(metadata) = &source.metadata {
        for (key, original) in &metadata.extensions {
            if key == REQUEST_ID_EXTENSION {
                extensions.insert(key.clone(), original.clone());
            } else if let Some(mut value) = actual.remove(key) {
                if value == *original {
                    value = original.clone();
                } else {
                    value.sort_all_objects();
                }
                extensions.insert(key.clone(), value);
            }
        }
    }
    let mut extra: Vec<_> = actual.into_iter().collect();
    extra.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (key, mut value) in extra {
        value.sort_all_objects();
        extensions.insert(key, value);
    }
    (!extensions.is_empty()).then_some(extensions)
}

fn control_identity(
    request: &ModelRequest,
    extensions: Option<JsonObject>,
    algorithm: &str,
    replays: bool,
) -> Result<String> {
    let identity = fingerprint(&(
        &request.provider_id,
        &request.model_id,
        &request.capability_snapshot,
        &request.config,
        request
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.startup.as_ref()),
        extensions,
        algorithm,
    ))?;
    if replays {
        fingerprint(&(identity, true))
    } else {
        Ok(identity)
    }
}

fn request_identity(
    request: &ModelRequest,
    extensions: Option<JsonObject>,
    algorithm: &str,
    replays: bool,
) -> Result<String> {
    fingerprint(&(
        control_identity(request, extensions, algorithm, replays)?,
        fingerprint(&(&request.system, &request.tools))?,
    ))
}

fn appended_contribution(
    counter: &dyn crate::host::ContextCounter,
    messages: &[Arc<Message>],
) -> Result<Contribution> {
    messages
        .iter()
        .try_fold(Contribution::default(), |total, message| {
            add(total, counter.message(message))
        })
}

fn request(
    scope: TimelineQueryScope,
    through: u64,
    kinds: &[&str],
    fields: &[&str],
) -> TimelineQuery {
    TimelineQuery {
        scope,
        from: None,
        through: Some(through),
        include_publishing: false,
        query: QuerySpec {
            filter: Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: kinds.iter().map(|kind| (*kind).into()).collect(),
            }),
            select: QuerySelect::Fields {
                fields: fields.iter().map(|field| (*field).into()).collect(),
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: NonZeroU64::new(128).unwrap(),
            after: None,
        }),
    }
}

fn estimation<'a>(
    summary: &'a Summary,
    local: Option<f64>,
    request_identity: Option<&str>,
    replay_ratio: f64,
    appended: bool,
) -> std::result::Result<(Estimate, &'a CounterConfiguration), ContextOpError> {
    let configuration = match &summary.configuration {
        Some(Configuration::Ready { counter }) => counter,
        Some(Configuration::Unsupported { .. }) => {
            return Err(ContextOpError::Model(HostError::failed(
                "The context model does not support persistent usage statistics",
            )));
        }
        Some(Configuration::Unavailable { message, .. }) => {
            return Err(ContextOpError::Model(HostError::failed(message)));
        }
        None => return Err(ContextOpError::NotConfigured),
    };
    let local = match local {
        Some(local) => local,
        None => {
            let plain = summary
                .local
                .ok_or_else(|| ContextOpError::Read(fault("missing local estimate")))?;
            plain + replay_bytes(summary).map_err(ContextOpError::Read)? as f64 * replay_ratio
        }
    };
    let identity = configuration.identity().map_err(ContextOpError::Read)?;
    let compatible = summary.calibration.as_ref().filter(|baseline| {
        baseline.configuration == identity
            && baseline.request_identity.as_deref() == request_identity
            && baseline.compression.as_deref()
                == summary
                    .compression
                    .as_ref()
                    .map(|compression| compression.event_id.as_str())
    });
    let (input, source) = match compatible {
        Some(baseline) => {
            let calibrated = baseline.prompt_tokens + local - baseline.local;
            let below_local = appended && calibrated < local;
            if below_local || !calibrated.is_finite() || (calibrated <= 0. && local > 0.) {
                (local, BaselineSource::FullEstimate)
            } else {
                (calibrated, BaselineSource::ProviderBaseline)
            }
        }
        None => (local, BaselineSource::FullEstimate),
    };
    let used = compatible.filter(|_| source == BaselineSource::ProviderBaseline);
    if !input.is_finite() || input < 0. {
        return Err(ContextOpError::Read(fault(
            "invalid calibrated input estimate",
        )));
    }
    Ok((
        Estimate {
            input,
            source,
            baseline: used.map(|baseline| baseline.prompt_tokens),
            delta: used.map(|baseline| local - baseline.local),
        },
        configuration,
    ))
}

fn reading(
    through: u64,
    summary: &Summary,
    local: Option<f64>,
    request_identity: Option<&str>,
    replay_ratio: f64,
) -> std::result::Result<UsageRead, ContextOpError> {
    let (estimate, configuration) =
        estimation(summary, local, request_identity, replay_ratio, false)?;
    Ok(UsageRead {
        through,
        context_window: configuration.limits.window,
        output_tokens: configuration.limits.output,
        threshold_tokens: configuration.limits.threshold,
        estimated_input_tokens: estimate.input,
        baseline_source: estimate.source,
    })
}

fn history_summary(
    history: &[crate::history::HistoryEntry],
    compaction: Option<&AgentEvent>,
    compaction_cut: Option<&TimelinePosition>,
    state: &State,
    counter: &dyn crate::host::ContextCounter,
) -> Result<Summary> {
    let empty = counter.fixed(None, None);
    let mut summary = Summary::default();
    for entry in history {
        sources::message(
            &mut summary,
            counter,
            (empty, counter.estimate(empty)),
            &entry.message,
        )?;
        summary.last_entry = Some(LastEntry {
            at: state.key(&entry.position)?,
            id: Some(entry.id.clone()),
        });
    }
    if let Some(event) = compaction {
        let EventKind::ContextCompaction(data) = &event.kind else {
            unreachable!("completed compaction")
        };
        let ContextCompactionResult::Completed {
            replacement,
            context_baseline,
            ..
        } = &data.outcome
        else {
            unreachable!("completed compaction")
        };
        let mut contribution = Contribution::default();
        let mut replacement_replay_bytes = 0u64;
        for message in replacement
            .iter()
            .chain(context_baseline.iter().map(|entry| entry.message.as_ref()))
        {
            let (plain, replay) = counter.message_parts(message);
            contribution = add(contribution, plain)?;
            replacement_replay_bytes = replacement_replay_bytes
                .checked_add(replay)
                .ok_or_else(|| fault("replay byte overflow"))?;
        }
        summary.compression = Some(Compression {
            event_id: event.id.clone(),
            cut: state.key(compaction_cut.expect("resolved compaction cut"))?,
            removed: Contribution::default(),
            replacement: contribution,
            removed_replay_bytes: 0,
            replacement_replay_bytes,
            removed_messages: Some(0),
            replacement_messages: Some((replacement.len() + context_baseline.len()) as u64),
        });
    }
    Ok(summary)
}

impl ContextUsage {
    #[allow(clippy::too_many_arguments, reason = "cold history inputs")]
    pub(crate) async fn count_initial_history(
        &self,
        through: u64,
        prefix_len: usize,
        history: &[crate::history::HistoryEntry],
        source: &crate::history::StreamedContext,
        request: &ModelRequest,
        model: &dyn ContextModel,
        cancel: CancellationToken,
    ) -> std::result::Result<Option<(InitialHistory, Estimate)>, HostError> {
        let _ = self.at(0, cancel.clone()).await;
        let branches = {
            let progress = self.progress.borrow();
            if !progress.needs_history {
                return Ok(None);
            }
            progress
                .state
                .as_ref()
                .expect("pending usage state")
                .branches
                .clone()
        };
        let Some(counter) = model.contribution_counter() else {
            return Ok(None);
        };
        let machine = tokio::select! {
            result = self.initialize(through, branches) =>
                result.map_err(|error| HostError::failed(error.to_string()))?,
            _ = cancel.cancelled() => return Err(HostError::Cancelled("Usage initialization cancelled".into())),
        };
        if !machine
            .model
            .as_ref()
            .and_then(|model| model.contribution_counter())
            .is_some_and(|configured| {
                configured.algorithm() == counter.algorithm()
                    && configured.replays_provider_output() == counter.replays_provider_output()
            })
        {
            return Ok(None);
        }
        let summary = history_summary(
            history,
            source.compaction.as_deref(),
            source.compaction_cut.as_ref(),
            &machine.state,
            counter,
        )
        .map_err(|error| HostError::failed(error.to_string()))?;
        let fixed = counter.fixed(
            request.system.as_deref(),
            request.tools.as_deref().map(Vec::as_slice),
        );
        let input = counter.estimate(
            add(
                add(
                    fixed,
                    total(&summary, counter.replays_provider_output())
                        .map_err(|error| HostError::failed(error.to_string()))?,
                )
                .map_err(|error| HostError::failed(error.to_string()))?,
                appended_contribution(
                    counter,
                    request.messages.get(prefix_len..).unwrap_or_default(),
                )
                .map_err(|error| HostError::failed(error.to_string()))?,
            )
            .map_err(|error| HostError::failed(error.to_string()))?,
        );
        Ok(Some((
            InitialHistory { machine, summary },
            Estimate {
                input,
                source: BaselineSource::FullEstimate,
                baseline: None,
                delta: None,
            },
        )))
    }

    pub(crate) async fn initialize_counted(
        &self,
        initial: InitialHistory,
        cancel: CancellationToken,
    ) -> std::result::Result<bool, HostError> {
        if !self.progress.borrow().needs_history {
            return Ok(false);
        }
        let through = initial.machine.source_through;
        *self.initial_history.lock().unwrap() = Some(initial);
        self.wake.notify_one();
        let mut progress = self.progress.subscribe();
        loop {
            let view = progress.borrow_and_update().clone();
            if let Some(error) = view.error {
                return Err(HostError::failed(error.to_string()));
            }
            if !view.needs_history {
                break;
            }
            tokio::select! {
                result = progress.changed() => result.map_err(|_| HostError::Cancelled("Usage owner closed".into()))?,
                _ = cancel.cancelled() => return Err(HostError::Cancelled("Usage initialization cancelled".into())),
                _ = self.cancel.cancelled() => return Err(HostError::Cancelled("Usage owner closed".into())),
            }
        }
        match self.at(through, cancel).await {
            Ok(_)
            | Err(
                ContextOpError::NotConfigured | ContextOpError::NotReady | ContextOpError::Model(_),
            ) => Ok(true),
            Err(ContextOpError::Read(error)) => Err(HostError::failed(error.to_string())),
        }
    }
    pub(crate) fn exclude_calibration(&self, request_id: &str) {
        let mut association = self.association.lock().unwrap();
        if association
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.request_id == request_id)
        {
            association.prepared = None;
        }
        if association
            .call
            .as_ref()
            .is_some_and(|call| call.request_id == request_id)
        {
            association.call = None;
        }
        association
            .measurements
            .retain(|_, call| call.request_id != request_id);
    }

    fn associate(&self, event: &AgentEvent) {
        let mut association = self.association.lock().unwrap();
        match &event.kind {
            EventKind::ContextPrepare(data) => {
                if association
                    .prepared
                    .as_ref()
                    .is_some_and(|prepared| prepared.request_id != data.request_id)
                {
                    association.prepared = None;
                }
            }
            EventKind::ModelCall(data) => {
                association.call = None;
                let Some(prepared) = association.prepared.take().filter(|prepared| {
                    prepared.request_id == data.request_id
                        && prepared.configuration == data.configuration
                        && prepared.prompt == data.prompt
                        && prepared
                            .request
                            .upgrade()
                            .is_some_and(|request| Arc::ptr_eq(&request, &data.request))
                }) else {
                    return;
                };
                association.call = Some(Arc::new(CallSource {
                    request_id: data.request_id.clone(),
                    source: TimelinePosition {
                        branch_id: self.timeline.branch_id(),
                        sequence: prepared.through,
                    },
                    anchor: TimelinePosition {
                        branch_id: self.timeline.branch_id(),
                        sequence: event.sequence,
                    },
                    calibration: prepared.calibration,
                }));
            }
            EventKind::ModelUsage(data) => {
                if let Some(call) = association.call.clone()
                    && call.request_id == data.request_id
                {
                    association.measurements.insert(event.sequence, call);
                }
            }
            EventKind::ContextConfigured(_)
            | EventKind::ContextCompaction(ContextCompactionData {
                outcome: ContextCompactionResult::Completed { .. },
                ..
            }) => {
                association.prepared = None;
                association.call = None;
            }
            _ => (),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "usage proof takes the request and counter"
    )]
    pub(crate) async fn reference(
        &self,
        source: &ContextPrepareData,
        through: u64,
        prefix_len: usize,
        request_value: &Arc<ModelRequest>,
        model: &dyn ContextModel,
        compaction: Option<&str>,
        cancel: CancellationToken,
    ) -> std::result::Result<Option<UsageEvidence>, HostError> {
        let source_through = source.through;
        if through > self.timeline.sequence() && through <= self.timeline.committed() {
            tokio::select! {result=self.publication(through)=>result.map_err(|error|HostError::failed(error.to_string()))?,_=cancel.cancelled()=>return Err(HostError::Cancelled("Usage proof cancelled".into()))}
        }
        tokio::select! {
            result = self.delivery(through) =>
                result.map_err(|error| HostError::failed(error.to_string()))?,
            _ = cancel.cancelled() => return Err(HostError::Cancelled("Usage proof cancelled".into())),
        }
        if through > source_through {
            let changed = self
                .timeline
                .query(TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: Some(TimelinePosition {
                        branch_id: self.timeline.branch_id(),
                        sequence: source_through + 1,
                    }),
                    through: Some(through),
                    include_publishing: false,
                    query: QuerySpec {
                        filter: Some(QueryFilter::And {
                            conditions: vec![
                                QueryFilter::In {
                                    value: QueryOperand::Field {
                                        path: "kind".into(),
                                    },
                                    values: [
                                        "input/consumed",
                                        "step/model-output-end",
                                        "step/tool-result",
                                        "context/configured",
                                        "context/compaction",
                                    ]
                                    .into_iter()
                                    .map(Into::into)
                                    .collect(),
                                },
                                QueryFilter::Or {
                                    conditions: vec![
                                        QueryFilter::In {
                                            value: QueryOperand::Field {
                                                path: "context.render".into(),
                                            },
                                            values: vec![true.into()],
                                        },
                                        QueryFilter::In {
                                            value: QueryOperand::Field {
                                                path: "kind".into(),
                                            },
                                            values: vec!["context/configured".into()],
                                        },
                                    ],
                                },
                                QueryFilter::Not {
                                    condition: Box::new(QueryFilter::In {
                                        value: QueryOperand::Field { path: "id".into() },
                                        values: compaction.into_iter().map(Into::into).collect(),
                                    }),
                                },
                            ],
                        }),
                        select: QuerySelect::Exists,
                        group_by: vec![],
                        pick: None,
                        order_by: vec![],
                    },
                    page: None,
                })
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let QueryOutput::Exists { exists } = changed.result else {
                unreachable!("request prefix changes")
            };
            if exists {
                return Ok(None);
            }
        }

        let view = match self.at(through, cancel.clone()).await {
            Ok(view) => view,
            Err(
                ContextOpError::Model(_) | ContextOpError::NotConfigured | ContextOpError::NotReady,
            ) => return Ok(None),
            Err(ContextOpError::Read(error)) => return Err(HostError::failed(error.to_string())),
        };
        let state = view.state.expect("ready usage state");
        if state.at(through) < state.initialized {
            return Ok(None);
        }
        let numeric = Numeric::new(
            self.timeline.clone(),
            self.timeline.sequence(),
            state.epoch.clone(),
            state.legacy_result.clone(),
            state.initialized,
        );
        let summary = numeric
            .prefix(state.current.as_ref(), state.at(through), true)
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        let Some(summary) = summary else {
            return Ok(None);
        };
        let Some(Configuration::Ready { counter }) = &summary.configuration else {
            return Ok(None);
        };
        if compaction.is_some_and(|id| {
            summary
                .compression
                .as_ref()
                .is_none_or(|current| current.event_id != id)
        }) {
            return Ok(None);
        }
        let Some(active_count) = summary
            .message_count
            .and_then(|count| {
                count.checked_sub(
                    summary
                        .compression
                        .as_ref()
                        .map_or(Some(0), |compression| compression.removed_messages)?,
                )
            })
            .and_then(|count| {
                count.checked_add(
                    summary
                        .compression
                        .as_ref()
                        .map_or(Some(0), |compression| compression.replacement_messages)?,
                )
            })
        else {
            return Ok(None);
        };
        if active_count != prefix_len as u64 {
            return Ok(None);
        }
        let Some(appended) = request_value.messages.get(prefix_len..) else {
            return Ok(None);
        };
        let Some(actual) = model.contribution_counter().filter(|actual| {
            actual.algorithm() == counter.algorithm
                && actual.replays_provider_output() == counter.replays_provider_output
        }) else {
            return Ok(None);
        };
        let replays = actual.replays_provider_output();
        let replay_ratio = if replays { actual.replay_ratio() } else { 0. };
        let identity = request_identity(
            request_value,
            substituted_extensions(request_value, &source.request),
            &counter.algorithm,
            replays,
        )
        .map_err(|error| HostError::failed(error.to_string()))?;
        let variant = identity != counter.request_identity;
        let request_local = if variant {
            let actual_control = control_identity(
                request_value,
                own_extensions(&source.request),
                &counter.algorithm,
                replays,
            )
            .map_err(|error| HostError::failed(error.to_string()))?;
            if counter.control_identity.as_deref() != Some(actual_control.as_str()) {
                return Ok(None);
            }
            let cached = self
                .dynamic_fixed
                .lock()
                .unwrap()
                .as_ref()
                .filter(|cached| {
                    cached.configuration == counter.event_id && cached.identity == identity
                })
                .map(|cached| cached.fixed);
            let fixed = cached.unwrap_or_else(|| {
                actual.fixed(
                    request_value.system.as_deref(),
                    request_value.tools.as_deref().map(Vec::as_slice),
                )
            });
            let contribution = total(&summary, replays)
                .and_then(|total| subtract(total, counter.fixed))
                .and_then(|messages| add(messages, fixed))
                .and_then(|messages| add(messages, appended_contribution(actual, appended)?))
                .map_err(|error| HostError::failed(error.to_string()))?;
            Some(actual.estimate(contribution))
        } else if appended.is_empty() {
            None
        } else {
            let contribution = total(&summary, replays)
                .and_then(|total| add(total, appended_contribution(actual, appended)?))
                .map_err(|error| HostError::failed(error.to_string()))?;
            Some(actual.estimate(contribution))
        };
        let (estimate, _) = estimation(
            &summary,
            request_local,
            variant.then_some(identity.as_str()),
            replay_ratio,
            !appended.is_empty(),
        )
        .map_err(|error| HostError::failed(error.to_string()))?;
        let request_identity = variant.then_some(identity);
        self.association.lock().unwrap().prepared = Some(PreparedSource {
            request_id: source.request_id.clone(),
            through,
            request: Arc::downgrade(request_value),
            configuration: source.configuration.clone(),
            prompt: source.prompt.clone(),
            calibration: RequestCalibration {
                appended: !appended.is_empty(),
                configuration: counter
                    .identity()
                    .map_err(|error| HostError::failed(error.to_string()))?,
                compression: summary
                    .compression
                    .as_ref()
                    .map(|compression| compression.event_id.clone()),
                request_identity,
                algorithm: counter.algorithm.clone(),
                local: request_local
                    .or_else(|| {
                        summary.local.and_then(|local| {
                            replay_bytes(&summary)
                                .ok()
                                .map(|replay| local + replay as f64 * replay_ratio)
                        })
                    })
                    .ok_or_else(|| HostError::failed("Missing request estimate"))?,
            },
        });
        Ok(Some(UsageEvidence {
            boundary: summary.last_entry.clone(),
            estimate,
            limits: counter.limits.clone(),
            replays,
            replay_ratio,
            base: sources::RequestBase {
                source: state.at(through),
                state,
                algorithm: counter.algorithm.clone(),
            },
        }))
    }

    pub(crate) async fn growth(
        &self,
        evidence: &UsageEvidence,
        after: &TimelinePosition,
    ) -> std::result::Result<Option<f64>, HostError> {
        let state = &evidence.base.state;
        Numeric::new(
            self.timeline.clone(),
            self.timeline.sequence(),
            state.epoch.clone(),
            state.legacy_result.clone(),
            state.initialized,
        )
        .growth(
            state.current.as_ref(),
            state
                .key(after)
                .map_err(|error| HostError::failed(error.to_string()))?,
            evidence.base.source,
            evidence.replay_ratio(),
        )
        .await
        .map_err(|error| HostError::failed(error.to_string()))
    }

    pub(crate) async fn read(
        &self,
        through: Option<u64>,
        cancel: CancellationToken,
    ) -> std::result::Result<UsageRead, ContextOpError> {
        let through = match through {
            Some(through) => through,
            None => {
                self.at(0, cancel.clone()).await?;
                self.timeline.sequence()
            }
        };
        let view = self.at(through, cancel).await?;
        let state = view.state.expect("ready usage state");
        let end = state.at(through);
        if end < state.initialized {
            return Err(ContextOpError::Model(HostError::failed(
                "Usage statistics were initialized after this request boundary",
            )));
        }
        let numeric = Numeric::new(
            self.timeline.clone(),
            self.timeline.sequence(),
            state.epoch.clone(),
            state.legacy_result.clone(),
            state.initialized,
        );
        let summary = numeric
            .prefix(state.current.as_ref(), end, true)
            .await
            .map_err(ContextOpError::Read)?
            .ok_or_else(|| ContextOpError::Read(fault("missing initialized usage total")))?;
        if let Some(Configuration::Ready { counter }) = &summary.configuration {
            let model = view
                .model
                .as_ref()
                .ok_or_else(|| ContextOpError::Read(fault("missing context counter")))?;
            let fixed = self
                .current_tools(counter, model.as_ref(), through)
                .await
                .map_err(ContextOpError::Read)?;
            let counter_model = model.contribution_counter();
            let replays = counter_model.map_or(counter.replays_provider_output, |actual| {
                actual.replays_provider_output()
            });
            let replay_ratio = if replays {
                counter_model.map_or(0., |actual| actual.replay_ratio())
            } else {
                0.
            };
            if fixed.fixed == counter.fixed {
                return reading(through, &summary, None, None, replay_ratio);
            }
            let counter_model = counter_model
                .ok_or_else(|| ContextOpError::Read(fault("missing additive counter")))?;
            let local = counter_model.estimate(
                add(
                    subtract(
                        total(&summary, replays).map_err(ContextOpError::Read)?,
                        counter.fixed,
                    )
                    .map_err(ContextOpError::Read)?,
                    fixed.fixed,
                )
                .map_err(ContextOpError::Read)?,
            );
            return reading(
                through,
                &summary,
                Some(local),
                Some(&fixed.identity),
                replay_ratio,
            );
        }
        reading(through, &summary, None, None, 0.)
    }

    async fn request_position(&self, through: u64) -> Result<Option<u64>> {
        let reply = self
            .timeline
            .query(TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: None,
                through: Some(through),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(QueryFilter::In {
                        value: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        values: vec![serde_json::json!("model/call")],
                    }),
                    select: QuerySelect::Fields {
                        fields: vec!["position.sequence".into()],
                    },
                    group_by: vec![],
                    pick: None,
                    order_by: vec![QueryOrder {
                        key: QueryOrderKey::Position,
                        direction: TimelineQueryDirection::Descending,
                    }],
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::MIN,
                    after: None,
                }),
            })
            .await?;
        Ok(match &reply.result {
            QueryOutput::Rows { rows } => {
                rows.first().and_then(|row| match row.values.as_slice() {
                    [QueryValue::Value { value }] => value.as_u64(),
                    _ => None,
                })
            }
            _ => None,
        })
    }

    async fn request_tools(&self, through: u64) -> Result<Option<Vec<ToolDefinition>>> {
        let reply = self
            .timeline
            .query(TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: None,
                through: Some(through),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(QueryFilter::In {
                        value: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        values: vec![serde_json::json!("model/call")],
                    }),
                    select: QuerySelect::Fields {
                        fields: vec!["data.request.tools".into()],
                    },
                    group_by: vec![],
                    pick: None,
                    order_by: vec![QueryOrder {
                        key: QueryOrderKey::Position,
                        direction: TimelineQueryDirection::Descending,
                    }],
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::MIN,
                    after: None,
                }),
            })
            .await?;
        let Some(value) = (match &reply.result {
            QueryOutput::Rows { rows } => {
                rows.first().and_then(|row| match row.values.as_slice() {
                    [QueryValue::Value { value }] => Some(value.clone()),
                    _ => None,
                })
            }
            _ => None,
        }) else {
            return Ok(None);
        };
        Ok(serde_json::from_value::<Option<Vec<ToolDefinition>>>(value)
            .ok()
            .flatten())
    }

    async fn current_tools(
        &self,
        configuration: &CounterConfiguration,
        model: &dyn ContextModel,
        through: u64,
    ) -> Result<DynamicFixed> {
        let sources = self.registry.sources();
        let versions = fingerprint(
            &sources
                .0
                .iter()
                .filter_map(|(key, status)| status.adopted.as_ref().map(|version| (key, version)))
                .collect::<Vec<_>>(),
        )?;
        let (identity, cached_tools) = match self.request_position(through).await? {
            Some(sequence) => (format!("request:{sequence}"), None),
            None => {
                let tools = self.registry.visible_declarations();
                let identity = format!("live:{}", fingerprint(&tools)?);
                (identity, Some(tools))
            }
        };
        let versions = format!("{versions}:{identity}");
        if let Some(cached) = self
            .dynamic_fixed
            .lock()
            .unwrap()
            .as_ref()
            .filter(|cached| {
                cached.configuration == configuration.event_id && cached.versions == versions
            })
        {
            return Ok(cached.clone());
        }
        let tools = match cached_tools {
            Some(tools) => Some(tools),
            None => self.request_tools(through).await?,
        };
        let mut system = self
            .fields(&configuration.event_id, through, &["data.system"])
            .await?;
        let system: Option<SystemPrompt> = sources::optional(system.remove(0))?;
        let identity = fingerprint(&(
            &configuration.control_identity,
            fingerprint(&(&system, &tools))?,
        ))?;
        let previous = self
            .dynamic_fixed
            .lock()
            .unwrap()
            .as_ref()
            .filter(|cached| {
                cached.configuration == configuration.event_id && cached.identity == identity
            })
            .map(|cached| cached.fixed);
        let counter = model
            .contribution_counter()
            .filter(|counter| counter.algorithm() == configuration.algorithm)
            .ok_or_else(|| fault("context counter algorithm changed"))?;
        let fixed = previous.unwrap_or_else(|| counter.fixed(system.as_ref(), tools.as_deref()));
        let value = DynamicFixed {
            configuration: configuration.event_id.clone(),
            versions,
            identity,
            fixed,
        };
        *self.dynamic_fixed.lock().unwrap() = Some(value.clone());
        Ok(value)
    }

    async fn at(
        &self,
        through: u64,
        cancel: CancellationToken,
    ) -> std::result::Result<Progress, ContextOpError> {
        if self.resolver.0.is_none() {
            return Err(ContextOpError::Model(HostError::failed(
                "Context compaction is not available",
            )));
        }
        if through > self.timeline.sequence() {
            return Err(ContextOpError::Read(AgentError::InvalidInput(
                "future usage boundary".into(),
            )));
        }
        self.handoff.fetch_max(through, Ordering::SeqCst);
        self.wanted.fetch_max(through, Ordering::SeqCst);
        self.wake.notify_one();
        let mut progress = self.progress.subscribe();
        loop {
            let view = progress.borrow_and_update().clone();
            if let Some(error) = &view.error {
                return Err(ContextOpError::Read(error.clone()));
            }
            if view.state.is_some()
                && view.covered >= through
                && (view.state.as_ref().is_none_or(|state| {
                    state
                        .current
                        .as_ref()
                        .is_none_or(|current| current.totals.configuration.is_none())
                }) || view.needs_history
                    || view.relevant_through > through
                    || view.saved_through >= view.relevant_through)
            {
                if let Some(error) = &view.unavailable {
                    return Err(ContextOpError::Model(error.clone()));
                }
                if view.needs_history {
                    return Err(ContextOpError::NotReady);
                }
                return Ok(view);
            }
            tokio::select! {
                changed = progress.changed() => changed.map_err(|_| ContextOpError::Read(AgentError::Closed("ContextUsage".into())))?,
                _ = cancel.cancelled() => return Err(ContextOpError::Model(HostError::Cancelled("Usage read cancelled".into()))),
                _ = self.cancel.cancelled() => {
                    return Err(ContextOpError::Read(if self.branch.phase() >= BranchPhase::Closing {
                        AgentError::Closed("ContextUsage".into())
                    } else {
                        AgentError::Reloading(CAPABILITY_RELOADING.into())
                    }));
                }
                _ = self.branch.closing() => return Err(ContextOpError::Read(AgentError::Closed("ContextUsage".into()))),
            }
        }
    }

    async fn delivery(&self, sequence: u64) -> Result<()> {
        tokio::select! {
            result = self.dispatcher.reached(sequence) => result.map_err(AgentError::from)?,
            _ = self.cancel.cancelled() => return Err(AgentError::Closed("ContextUsage".into())),
            _ = self.branch.closing() => return Err(AgentError::Closed("ContextUsage".into())),
        }
        Ok(())
    }

    async fn publication(&self, sequence: u64) -> Result<()> {
        tokio::select! {
            result = self.timeline.published(sequence) => result.map_err(AgentError::from)?,
            _ = self.cancel.cancelled() => return Err(AgentError::Closed("ContextUsage".into())),
            _ = self.branch.closing() => return Err(AgentError::Closed("ContextUsage".into())),
        }
        Ok(())
    }

    async fn save(&self, machine: &mut Machine) -> Result<()> {
        let pending = machine.numeric.take_pending();
        if pending.is_empty() {
            return Ok(());
        }
        let count = pending.len();
        let mut drafts = Vec::with_capacity(count);
        for (index, reference) in pending.into_iter().enumerate() {
            let at = reference.at;
            let mut state = machine.state.clone();
            state.current = Some(reference);
            let source_through = if index + 1 == count {
                machine.source_through
            } else if at.branch == state.branches.len() as u32 - 1 {
                at.sequence
            } else {
                0
            };
            drafts.push(EventDraft::new(EventKind::Extension(
                ExtensionEvent::new(
                    "context-usage",
                    "recovered",
                    serde_json::to_value(Recovered {
                        schema: SCHEMA.into(),
                        source_through,
                        state,
                    })
                    .map_err(|error| fault(error.to_string()))?,
                )
                .expect("usage numeric key"),
            )));
        }
        let written = self.timeline.append_batch(drafts)?;
        let last = written.last().expect("numeric result");
        self.publication(last.sequence).await?;
        machine.result = last.sequence;
        machine.result_id = Some(last.id.clone());
        machine.saved_through = machine.source_through;
        machine.numeric.published(machine.result);
        Ok(())
    }

    async fn cover(&self, machine: &mut Machine) -> Result<()> {
        if machine.needs_history || machine.relevant_through <= machine.saved_through {
            return Ok(());
        }
        let Some(result_id) = &machine.result_id else {
            return Ok(());
        };
        let event = self.timeline.append(
            EventKind::Extension(
                ExtensionEvent::new(
                    "context-usage",
                    "covered",
                    serde_json::to_value(Covered {
                        schema: "context-usage-covered/v1".into(),
                        result_id: result_id.clone(),
                        source_through: machine.source_through,
                    })
                    .map_err(|error| fault(error.to_string()))?,
                )
                .expect("usage covered key"),
            )
            .into(),
        )?;
        self.publication(event.sequence).await?;
        machine.saved_through = machine.source_through;
        Ok(())
    }

    fn publish(&self, machine: &Machine, covered: u64) {
        self.progress.send_replace(Progress {
            state: Some(Arc::new(machine.state.clone())),
            covered,
            relevant_through: machine.relevant_through,
            saved_through: machine.saved_through,
            unavailable: machine.unavailable.clone(),
            needs_history: machine.needs_history,
            model: machine.model.clone(),
            error: None,
        });
    }
}

pub(crate) struct ContextUsagePlugin {
    usage: ServiceKey<ContextUsage>,
    timeline: ServiceKey<Timeline>,
    resolver: ServiceKey<ContextModelHost>,
    registry: ServiceKey<ToolRegistry>,
    dispatcher: ServiceKey<Dispatcher>,
    branch: ServiceKey<BranchLifecycle>,
}

impl ContextUsagePlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            usage: names.key()?,
            timeline: names.key()?,
            resolver: names.key()?,
            registry: names.key()?,
            dispatcher: names.key()?,
            branch: names.key()?,
        })
    }
}

impl DynPlugin for ContextUsagePlugin {
    fn name(&self) -> &str {
        "ContextUsage"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.resolver.erase(),
            self.registry.erase(),
            self.dispatcher.erase(),
            self.branch.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let owner = Arc::new(ContextUsage {
                timeline: ctx.require_at(&self.timeline)?,
                resolver: ctx.require_at(&self.resolver)?,
                registry: ctx.require_at(&self.registry)?,
                dynamic_fixed: Mutex::new(None),
                dispatcher: ctx.require_at(&self.dispatcher)?,
                branch: ctx.require_at(&self.branch)?,
                wanted: AtomicU64::new(0),
                handoff: AtomicU64::new(0),
                wake: Notify::new(),
                progress: watch::channel(Progress::default()).0,
                tasks: TaskTracker::new(),
                cancel: ctx.cancellation_token(),
                errors: Mutex::new(Vec::new()),
                association: Mutex::new(Association::default()),
                initial_history: Mutex::new(None),
            });
            let cleanup = owner.clone();
            ctx.effect(move || async move {
                cleanup.cancel.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                AgentError::aggregate(cleanup.errors.lock().unwrap().clone()).map_err(Into::into)
            })?;
            if owner.resolver.0.is_some() {
                let initial = owner.timeline.sequence();
                let notify = owner.clone();
                owner.dispatcher.listen(
                    ctx,
                    "ContextUsage".to_owned(),
                    vec![
                        "context/configured".to_owned(),
                        "input/consumed".to_owned(),
                        "step/model-output-end".to_owned(),
                        "step/tool-result".to_owned(),
                        "context/compaction".to_owned(),
                        "model/usage".to_owned(),
                        "context/prepare".to_owned(),
                        "model/call".to_owned(),
                        "turn/end".to_owned(),
                    ],
                    Arc::new(move |event| {
                        let owner = notify.clone();
                        Box::pin(async move {
                            owner.associate(&event);
                            if matches!(event.kind, EventKind::TurnEnd(_)) {
                                owner.handoff.fetch_max(event.sequence, Ordering::SeqCst);
                            }
                            owner.wanted.fetch_max(event.sequence, Ordering::SeqCst);
                            owner.wake.notify_one();
                            Ok(())
                        })
                    }),
                )?;
                let task = owner.clone();
                owner.tasks.spawn(async move {
                    let started = tokio::select! {
                        started = task.branch.activated() => started,
                        _ = task.cancel.cancelled() => false,
                    };
                    if !started {
                        return;
                    }
                    let result = tokio::select! {
                        result = AssertUnwindSafe(task.run(initial)).catch_unwind() => result
                            .map_err(|panic| fault(crate::host::panic_message(panic)))
                            .and_then(|result| result),
                        _ = task.cancel.cancelled() => return,
                        _ = task.branch.closing() => return,
                    };
                    if let Err(error) = result {
                        if matches!(error, AgentError::Closed(_))
                            && (task.cancel.is_cancelled()
                                || task.branch.phase() >= dim_agent_runtime::BranchPhase::Closing)
                        {
                            return;
                        }
                        task.errors.lock().unwrap().push(error.clone());
                        task.progress
                            .send_modify(|progress| progress.error = Some(error.clone()));
                        task.dispatcher.fail(error.into());
                    }
                });
            }
            ctx.provide_at(self.usage.clone(), owner)?;
            Ok(Effect::Done)
        })
    }
}
