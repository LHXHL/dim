pub mod host_config;
pub mod mcp_names;

use crate::host::*;
use dim_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Names, Registration, Registrations, SessionConfig,
    SessionLifecycle, SessionScope,
};
use dim_agent_types::*;
use rutis::host::{
    BoxFuture, CallError, CtxHost, DynPlugin, Effect, ErrorKind, InstanceId, Key, TypeKey,
};
use rutis::{Ctx, Error, Event};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolProviderChanged {
    #[serde(skip)]
    pub name: String,
}
impl Event for ToolProviderChanged {
    const NAME: &'static str = "";
    type Value = ();
    fn name(&self) -> &str {
        &self.name
    }
}

pub fn tool_provider_changes(session: InstanceId) -> String {
    format!("dim/tools/{session}/provider-changed")
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolModeChanged {
    #[serde(skip)]
    pub name: String,
    pub mode: ToolMode,
}
impl Event for ToolModeChanged {
    const NAME: &'static str = "";
    type Value = ();
    fn name(&self) -> &str {
        &self.name
    }
}

pub fn tool_mode_changes(session: InstanceId) -> String {
    format!("dim/tools/{session}/mode-changed")
}

#[derive(Clone, Default)]
pub struct ToolCallPublication(watch::Sender<Option<BatchPosition>>);

#[derive(Clone)]
struct BatchPosition {
    sequence: u64,
    timeline: dim_agent_runtime::Timeline,
}

impl ToolCallPublication {
    pub(crate) fn assign(&self, timeline: &dim_agent_runtime::Timeline, sequence: u64) {
        let previous = self.0.send_replace(Some(BatchPosition {
            sequence,
            timeline: timeline.clone(),
        }));
        assert!(previous.is_none(), "a batch is assigned once");
    }

    pub fn is_published(&self) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|batch| batch.timeline.publication_state().published >= batch.sequence)
    }

    pub async fn published(&self) -> bool {
        let mut assigned = self.0.subscribe();
        let batch = match assigned.wait_for(Option::is_some).await {
            Ok(position) => position.clone().expect("assigned batch"),
            Err(_) => return false,
        };
        batch.timeline.published(batch.sequence).await.is_ok()
    }
}

#[derive(Clone, Default)]
pub struct McpBindingOwner(Arc<Mutex<Option<crate::methods::Caller>>>);
impl McpBindingOwner {
    pub fn adopt(&self, caller: &crate::methods::Caller) {
        let mut owner = self.0.lock().unwrap();
        if owner.as_ref().is_none_or(|caller| caller.is_closed()) {
            *owner = Some(caller.clone());
        }
    }
    pub fn resolve(&self, recipient: &str) -> McpToolOwner {
        let owner = self.0.lock().unwrap();
        match owner.as_ref() {
            None => McpToolOwner::Unknown,
            Some(caller) if caller.is_closed() => McpToolOwner::Unknown,
            Some(caller) if caller.id() == recipient => McpToolOwner::Own,
            Some(_) => McpToolOwner::Other,
        }
    }
}

#[derive(Clone)]
pub struct McpToolProvenance {
    pub origin: McpToolOrigin,
    pub owner: Option<McpBindingOwner>,
}

pub trait ToolHandler: Send + Sync + 'static {
    fn resolve_write(&self, call: ToolCall, _: CancellationToken) -> HostFuture<'_, ToolCall> {
        Box::pin(async move { Ok(call) })
    }
    fn risk(&self, _: &ToolCall) -> Option<&'static str> {
        None
    }
    fn approval_env(&self, _: &ToolCall, _: &ToolExecutionContext) -> Option<String> {
        None
    }
    fn mcp_origin(&self) -> Option<McpToolOrigin> {
        None
    }
    fn mcp_owner(&self) -> Option<McpBindingOwner> {
        None
    }
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        ToolConcurrency::Exclusive
    }
    fn claim(&self, _: &ToolCall, _: &ToolExecutionContext) -> Option<Box<dyn ToolClaim>> {
        None
    }
    fn claim_in_batch(
        &self,
        call: &ToolCall,
        context: &ToolExecutionContext,
        _: &ToolCallPublication,
    ) -> Option<Box<dyn ToolClaim>> {
        self.claim(call, context)
    }
    fn execute_in_batch(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
        _: Option<ToolCallPublication>,
    ) -> HostFuture<'_, ToolResult> {
        self.execute(call, context, cancel)
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult>;
}

pub trait ToolClaim: Send + Sync {
    fn dispatch(
        self: Box<Self>,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'static, ToolResult>;
}
pub struct ToolContribution {
    pub definition: ToolDefinition,
    pub handler: Arc<dyn ToolHandler>,
}

pub trait ToolProvider: Send + Sync + 'static {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>>;
}

struct Provider {
    source: Arc<dyn ToolProvider>,
    activation: Option<Activation>,
}

struct Activation {
    tool: String,
    start: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

pub struct ToolSourceSet {
    pub key: String,
    pub version: String,
    pub tools: Vec<Arc<ToolContribution>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolSourcesObserveError {
    #[error("{message}")]
    Callback {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeCode")]
        cause_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeData")]
        cause_data: Option<serde_json::Value>,
    },
}

impl From<CallError> for ToolSourcesObserveError {
    fn from(error: CallError) -> Self {
        if let Some(remote) = error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
        {
            return match remote {
                rutis_bridge::session::Error::Remote { message, .. } => Self::Callback {
                    message: message.clone(),
                    cause_code: remote.code().map(str::to_owned),
                    cause_data: remote.data(),
                },
                other => Self::Callback {
                    message: other.to_string(),
                    cause_code: other.code().map(str::to_owned),
                    cause_data: other.data(),
                },
            };
        }
        Self::Callback {
            message: error.to_string(),
            cause_code: None,
            cause_data: None,
        }
    }
}

pub struct ToolSourcesView {
    state: watch::Receiver<ToolSourcesState>,
    generation: CancellationToken,
}

#[rutis::service]
impl ToolSourcesView {
    pub fn get(&self) -> ToolSourcesState {
        self.state.borrow().clone()
    }

    pub async fn observe(
        &self,
        ctx: &Ctx,
        notify: impl Fn(ToolSourcesState) -> BoxFuture<'static, Result<(), ToolSourcesObserveError>>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ToolSourcesObserveError> {
        let caller_cancel = ctx.cancellation_token();
        let mut state = self.state.clone();
        loop {
            if self.generation.is_cancelled() || caller_cancel.is_cancelled() {
                return Ok(());
            }
            let snapshot = state.borrow_and_update().clone();
            let delivery = notify(snapshot);
            tokio::select! {
                biased;
                _ = self.generation.cancelled() => return Ok(()),
                _ = caller_cancel.cancelled() => return Ok(()),
                result = delivery => result?,
            }
            tokio::select! {
                biased;
                _ = self.generation.cancelled() => return Ok(()),
                _ = caller_cancel.cancelled() => return Ok(()),
                changed = state.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolSourcesState(pub BTreeMap<String, ToolSourceStatus>);
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolSourceStatus {
    pub adopted: Option<String>,
    pub rejected: Option<ToolSourceRejection>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolSourceRejection {
    pub version: String,
    pub reason: String,
}

pub type AdoptionId = String;

#[derive(Clone, Default)]
pub struct ToolCancelled(CancellationToken);

impl ToolCancelled {
    pub fn new(token: CancellationToken) -> Self {
        Self(token)
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.0.cancelled().await
    }
}

impl serde::Serialize for ToolCancelled {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let token = self.0.clone();
        rutis_bridge::session::Dynamic(rutis_bridge::session::Value::future(async move {
            token.cancelled().await;
            Ok(rutis_bridge::session::Value::Undefined)
        }))
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignToolCall {
    pub session_id: String,
    pub branch_id: String,
    pub turn_id: String,
    pub call_id: String,
    pub arguments: JsonObject,
    pub config: SessionConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolCallbackError {
    #[error("{message}")]
    Failed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeCode")]
        cause_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeData")]
        cause_data: Option<serde_json::Value>,
    },
}

impl From<CallError> for ToolCallbackError {
    fn from(error: CallError) -> Self {
        if let Some(remote) = error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
        {
            return match remote {
                rutis_bridge::session::Error::Remote { message, .. } => Self::Failed {
                    message: message.clone(),
                    cause_code: remote.code().map(str::to_owned),
                    cause_data: remote.data(),
                },
                other if other.code() == Some("bad-value") => Self::Failed {
                    message: format!("invalid tool result: {other}"),
                    cause_code: Some("bad-value".into()),
                    cause_data: other.data(),
                },
                other => Self::Failed {
                    message: other.to_string(),
                    cause_code: other.code().map(str::to_owned),
                    cause_data: other.data(),
                },
            };
        }
        Self::Failed {
            message: error.to_string(),
            cause_code: None,
            cause_data: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    Duplicate { message: String },
    #[error("{message}")]
    Unavailable { message: String },
    #[error("{message}")]
    Reloading { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    ExecutionFailed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeCode")]
        cause_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "causeData")]
        cause_data: Option<serde_json::Value>,
    },
    #[error("{message}")]
    Closed { message: String },
}

impl ToolError {
    pub(crate) fn into_host_error(self) -> HostError {
        match self {
            Self::Reloading { .. } => HostError::Cancelled(CAPABILITY_RELOADING.into()),
            Self::Cancelled { message } => HostError::Cancelled(message),
            Self::Closed { message } => HostError::classified(HostErrorKind::OwnerClosed, message),
            other => HostError::failed(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRegistrationOptions {
    #[serde(default)]
    pub concurrency: Option<ToolConcurrency>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Declarations {
    pub tools: Vec<ToolDefinition>,
    pub sources: Vec<ToolSourceVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
    pub adoption: AdoptionId,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Released {
    pub released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claimed {
    pub claimed: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCall {
    pub adoption: AdoptionId,
    pub call: ToolCall,
    pub caller: ToolExecutionContext,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveWrite {
    pub adoption: AdoptionId,
    pub call: ToolCall,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimCalls {
    pub adoption: AdoptionId,
    pub calls: Vec<ToolCall>,
    pub context: ToolExecutionContext,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseClaims {
    pub branch_id: String,
    pub request_id: String,
    pub call_ids: Vec<String>,
}

pub(crate) struct ToolAdmissionInfo {
    pub(crate) risk: Option<String>,
    pub(crate) approval_env: Option<String>,
    pub(crate) mcp_origin: Option<McpToolOrigin>,
    pub(crate) mcp_owner: Option<McpBindingOwner>,
}

type ToolExecuteCallback = Arc<
    dyn Fn(
            ForeignToolCall,
            ToolCancelled,
        ) -> BoxFuture<'static, Result<ToolResult, ToolCallbackError>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct Sources {
    current: BTreeMap<String, Arc<ToolSourceSet>>,
    replaced: HashMap<(String, String), Weak<ToolSourceSet>>,
    held: HashSet<(String, String)>,
}

const CONTRIBUTED: &str = "#contributed";

struct Offered {
    registration: Arc<Registration<Arc<ToolContribution>>>,
    set: Arc<ToolSourceSet>,
}

struct EffectCleanup {
    handle: tokio::runtime::Handle,
    disposer: rutis::Disposer,
}

impl EffectCleanup {
    fn dispose(self) {
        self.handle.spawn(self.disposer.dispose());
    }
}

struct AdoptionRecord {
    tools: HashMap<String, Arc<ToolContribution>>,
    sets: Vec<Arc<ToolSourceSet>>,
    cleanup: EffectCleanup,
}

type ClaimKey = (String, String, String);

struct ClaimEntry {
    seq: u64,
    claim: Box<dyn ToolClaim>,
    cleanup: EffectCleanup,
}

enum RunDispatch {
    Bare,
    InBatch(Option<ToolCallPublication>),
}

pub struct ToolRegistry {
    host_config: Mutex<host_config::Shared>,
    host: Vec<Arc<ToolContribution>>,
    configured: Option<Vec<String>>,
    excluded: HashSet<String>,
    tools: Arc<Registrations<Arc<ToolContribution>>>,
    providers: Arc<Registrations<Provider>>,
    offered: Mutex<HashMap<String, Offered>>,
    missing: Mutex<HashSet<String>>,
    mode: Mutex<ToolMode>,
    mode_changes: watch::Sender<ToolMode>,
    session_id: String,
    config: Arc<SessionConfig>,
    refreshing: Mutex<()>,
    sources: Mutex<Sources>,
    state: watch::Sender<ToolSourcesState>,
    adoptions: Arc<Mutex<HashMap<AdoptionId, AdoptionRecord>>>,
    claims: Arc<Mutex<HashMap<ClaimKey, ClaimEntry>>>,
    claim_seq: AtomicU64,
    live: Arc<Mutex<Live>>,
    closed: CancellationToken,
}

static LIVE_REVISION: AtomicU64 = AtomicU64::new(0);

fn next_live_revision() -> u64 {
    LIVE_REVISION.fetch_add(1, Ordering::SeqCst) + 1
}

type LiveEmitter = Arc<dyn Fn(ToolLiveSnapshot) + Send + Sync>;

pub struct LiveUpdate(Option<(ToolLiveSnapshot, LiveEmitter)>);

impl LiveUpdate {
    pub fn emit(self) {
        if let Some((snapshot, emitter)) = self.0 {
            emitter(snapshot);
        }
    }
}

#[derive(Default)]
struct Live {
    branches: BTreeMap<String, LiveBranch>,
    last_revision: Option<u64>,
    emitter: Option<LiveEmitter>,
    sealed: bool,
}

pub(crate) struct LiveBatchEntry {
    pub(crate) call_id: String,
    pub(crate) segment: usize,
    pub(crate) is_ask_user: bool,
}

struct LiveBatchCall {
    call_id: String,
    segment: usize,
    is_ask_user: bool,
    waiting_approval: bool,
    ended: bool,
}

struct LiveBatch {
    request_id: String,
    call_event_id: String,
    calls: Vec<LiveBatchCall>,
}

impl LiveBatch {
    fn to_snapshot(&self) -> ToolLiveBatch {
        let head_segment = self
            .calls
            .iter()
            .filter(|call| !call.ended)
            .map(|call| call.segment)
            .min()
            .unwrap_or(usize::MAX);
        ToolLiveBatch {
            request_id: self.request_id.clone(),
            call_event_id: self.call_event_id.clone(),
            calls: self
                .calls
                .iter()
                .map(|call| ToolLiveCall {
                    call_id: call.call_id.clone(),
                    phase: if call.ended {
                        ToolLivePhase::Ended
                    } else if call.is_ask_user
                        || call.segment > head_segment
                        || call.waiting_approval
                    {
                        ToolLivePhase::Pending
                    } else {
                        ToolLivePhase::Active
                    },
                })
                .collect(),
        }
    }
}

#[derive(Default)]
struct LiveBranch {
    revision: u64,
    waiting: BTreeSet<(String, String)>,
    batch: Option<LiveBatch>,
}

impl LiveBranch {
    fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.batch.is_none()
    }

    fn snapshot(&self, branch_id: &str, revision: u64) -> ToolLiveSnapshot {
        ToolLiveSnapshot {
            branch_id: branch_id.to_owned(),
            revision,
            waiting: self
                .waiting
                .iter()
                .map(|(request_id, call_id)| ToolLiveWaiting {
                    request_id: request_id.clone(),
                    call_id: call_id.clone(),
                })
                .collect(),
            batch: self.batch.as_ref().map(LiveBatch::to_snapshot),
        }
    }
}

impl ToolRegistry {
    pub(crate) fn try_live_snapshot(registry: &Self, branch_id: &str) -> Option<ToolLiveSnapshot> {
        let mut live = registry.live.lock().unwrap();
        if live.sealed {
            return None;
        }
        if let Some(branch) = live.branches.get(branch_id) {
            return Some(branch.snapshot(branch_id, branch.revision));
        }
        let revision = match live.last_revision {
            Some(revision) => revision,
            None => {
                let revision = next_live_revision();
                live.last_revision = Some(revision);
                revision
            }
        };
        Some(ToolLiveSnapshot {
            branch_id: branch_id.to_owned(),
            revision,
            waiting: Vec::new(),
            batch: None,
        })
    }

    fn set_live_emitter(&self, emitter: LiveEmitter) {
        let mut live = self.live.lock().unwrap();
        if !live.sealed {
            live.emitter = Some(emitter);
        }
    }

    pub fn live_waiting_deferred(
        registry: &Self,
        branch_id: &str,
        request_id: &str,
        call_id: &str,
        waiting: bool,
    ) -> LiveUpdate {
        let key = (request_id.to_owned(), call_id.to_owned());
        registry.change_live_deferred(branch_id, move |branch| {
            if waiting {
                branch.waiting.insert(key)
            } else {
                branch.waiting.remove(&key)
            }
        })
    }

    pub fn clear_live_waiting_deferred(
        registry: &Self,
        keys: &[(String, String, String)],
    ) -> Vec<LiveUpdate> {
        let mut by_branch: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
        for (branch_id, request_id, call_id) in keys {
            by_branch
                .entry(branch_id.as_str())
                .or_default()
                .push((request_id.as_str(), call_id.as_str()));
        }
        let mut updates = Vec::with_capacity(by_branch.len());
        for (branch_id, items) in by_branch {
            let update = registry.change_live_deferred(branch_id, |branch| {
                let mut changed = false;
                for (request_id, call_id) in items {
                    changed |= branch
                        .waiting
                        .remove(&(request_id.to_owned(), call_id.to_owned()));
                }
                changed
            });
            if update.0.is_some() {
                updates.push(update);
            }
        }
        updates
    }

    pub(crate) fn start_live_batch(
        registry: &Self,
        branch_id: &str,
        request_id: String,
        call_event_id: String,
        entries: Vec<LiveBatchEntry>,
    ) {
        if entries.len() < 2 {
            return;
        }
        let batch = LiveBatch {
            request_id,
            call_event_id,
            calls: entries
                .into_iter()
                .map(|entry| LiveBatchCall {
                    call_id: entry.call_id,
                    segment: entry.segment,
                    is_ask_user: entry.is_ask_user,
                    waiting_approval: false,
                    ended: false,
                })
                .collect(),
        };
        registry
            .change_live_deferred(branch_id, move |branch| {
                branch.batch = Some(batch);
                true
            })
            .emit();
    }

    pub(crate) fn live_batch_approval(
        registry: &Self,
        branch_id: &str,
        request_id: &str,
        call_id: &str,
        waiting: bool,
    ) {
        registry
            .change_live_deferred(branch_id, |branch| {
                let Some(batch) = branch.batch.as_mut() else {
                    return false;
                };
                if batch.request_id != request_id {
                    return false;
                }
                let before = batch.to_snapshot();
                let Some(call) = batch.calls.iter_mut().find(|call| call.call_id == call_id) else {
                    return false;
                };
                if call.waiting_approval == waiting {
                    return false;
                }
                call.waiting_approval = waiting;
                batch.to_snapshot() != before
            })
            .emit();
    }

    pub(crate) fn end_live_batch_call(
        registry: &Self,
        branch_id: &str,
        call_event_id: &str,
        index: usize,
    ) {
        registry
            .change_live_deferred(branch_id, |branch| {
                let Some(batch) = branch.batch.as_mut() else {
                    return false;
                };
                if batch.call_event_id != call_event_id {
                    return false;
                }
                let Some(call) = batch.calls.get_mut(index) else {
                    return false;
                };
                if call.ended {
                    return false;
                }
                call.ended = true;
                if batch.calls.iter().all(|call| call.ended) {
                    branch.batch = None;
                }
                true
            })
            .emit();
    }

    pub(crate) fn finish_live_batch(registry: &Self, branch_id: &str, call_event_id: &str) {
        registry
            .change_live_deferred(branch_id, |branch| {
                if branch
                    .batch
                    .as_ref()
                    .is_some_and(|batch| batch.call_event_id == call_event_id)
                {
                    branch.batch = None;
                    true
                } else {
                    false
                }
            })
            .emit();
    }

    pub(crate) fn clear_live_batch(registry: &Self, branch_id: &str) {
        registry
            .change_live_deferred(branch_id, |branch| branch.batch.take().is_some())
            .emit();
    }

    pub(crate) fn clear_live_branch(registry: &Self, branch_id: &str) {
        registry
            .change_live_deferred(branch_id, |branch| {
                if branch.waiting.is_empty() && branch.batch.is_none() {
                    return false;
                }
                branch.waiting.clear();
                branch.batch = None;
                true
            })
            .emit();
    }

    fn seal_live(&self) {
        let updates: Vec<LiveUpdate> = {
            let mut live = self.live.lock().unwrap();
            live.sealed = true;
            let emitter = live.emitter.take();
            let branches = std::mem::take(&mut live.branches);
            let Some(emitter) = emitter else {
                return;
            };
            branches
                .into_keys()
                .map(|branch_id| {
                    let revision = next_live_revision();
                    live.last_revision = Some(revision);
                    LiveUpdate(Some((
                        ToolLiveSnapshot {
                            branch_id,
                            revision,
                            waiting: Vec::new(),
                            batch: None,
                        },
                        emitter.clone(),
                    )))
                })
                .collect()
        };
        for update in updates {
            update.emit();
        }
    }

    fn change_live_deferred(
        &self,
        branch_id: &str,
        change: impl FnOnce(&mut LiveBranch) -> bool,
    ) -> LiveUpdate {
        let mut live = self.live.lock().unwrap();
        if live.sealed {
            return LiveUpdate(None);
        }
        let mut branch = live.branches.remove(branch_id).unwrap_or_default();
        if !change(&mut branch) {
            if !branch.is_empty() {
                live.branches.insert(branch_id.to_owned(), branch);
            }
            return LiveUpdate(None);
        }
        let revision = next_live_revision();
        live.last_revision = Some(revision);
        let snapshot = branch.snapshot(branch_id, revision);
        if !branch.is_empty() {
            branch.revision = revision;
            live.branches.insert(branch_id.to_owned(), branch);
        }
        LiveUpdate(live.emitter.clone().map(|emitter| (snapshot, emitter)))
    }
}

pub(crate) fn session_config(registry: &ToolRegistry) -> &SessionConfig {
    &registry.config
}

#[cfg(test)]
impl ToolRegistry {
    pub(crate) fn empty_for_test() -> Self {
        Self {
            host: Vec::new(),
            host_config: Mutex::default(),
            configured: None,
            excluded: HashSet::new(),
            tools: Arc::default(),
            providers: Arc::default(),
            offered: Mutex::default(),
            missing: Mutex::default(),
            mode: Mutex::new(ToolMode::Normal),
            mode_changes: watch::Sender::new(ToolMode::Normal),
            session_id: "test".into(),
            config: Arc::new(SessionConfig::default()),
            refreshing: Mutex::default(),
            sources: Mutex::default(),
            state: watch::Sender::new(ToolSourcesState::default()),
            adoptions: Arc::default(),
            claims: Arc::default(),
            claim_seq: AtomicU64::new(0),
            live: Arc::default(),
            closed: CancellationToken::new(),
        }
    }
}

#[rutis::service(name = "toolRegistry")]
impl ToolRegistry {
    pub fn register(
        &self,
        ctx: &Ctx,
        declaration: ToolDefinition,
        execute: impl Fn(
            ForeignToolCall,
            ToolCancelled,
        ) -> BoxFuture<'static, Result<ToolResult, ToolCallbackError>>
        + Send
        + Sync
        + 'static,
        options: Option<ToolRegistrationOptions>,
    ) -> Result<(), ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        if declaration.risk.as_ref().is_none_or(|risk| risk.is_empty()) {
            return Err(ToolError::Invalid {
                message: format!("tool {} must declare its risk", declaration.name),
            });
        }
        let concurrency = options
            .and_then(|options| options.concurrency)
            .unwrap_or(ToolConcurrency::Exclusive);
        self.insert_tool(
            ctx,
            ToolContribution {
                definition: declaration,
                handler: Arc::new(CallbackTool {
                    execute: Arc::new(execute),
                    generation: ctx.cancellation_token(),
                    session_id: self.session_id.clone(),
                    config: self.config.clone(),
                    concurrency,
                }),
            },
        )
    }

    fn with_configured<T>(&self, select: impl FnOnce(Option<&[String]>) -> T) -> T {
        let snapshot = self.host_config.lock().unwrap().current();
        match snapshot {
            Some(snapshot) => select(snapshot.effective_tools(&self.config).as_deref()),
            None => select(self.configured.as_deref()),
        }
    }

    pub fn declarations(&self) -> Declarations {
        self.with_configured(|names| self.declarations_for(names))
    }

    pub fn sources(&self) -> ToolSourcesState {
        self.state.borrow().clone()
    }

    pub fn visible_declarations(&self) -> Vec<ToolDefinition> {
        let declared = self.declarations().tools;
        project(self.effective_of(&declared), &declared).0
    }

    pub fn delegated_declarations(&self) -> Vec<ToolDefinition> {
        let declared = self.declarations().tools;
        project(self.mode(), &declared).1
    }

    pub fn mode(&self) -> ToolMode {
        *self.mode.lock().unwrap()
    }

    pub fn effective_mode(&self) -> ToolMode {
        self.with_configured(|names| self.effective_mode_for(names))
    }

    pub fn set_mode(&self, mode: ToolMode) -> Result<(), ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let changed = {
            let mut current = self.mode.lock().unwrap();
            if *current != mode {
                *current = mode;
                true
            } else {
                false
            }
        };
        if changed {
            self.mode_changes.send_replace(mode);
        }
        Ok(())
    }

    pub fn adopt(
        &self,
        ctx: &Ctx,
        tools: Vec<ToolDefinition>,
        sources: Vec<ToolSourceVersion>,
    ) -> Result<Adoption, ToolError> {
        self.with_configured(|names| self.adopt_for(ctx, tools, sources, names))
    }

    pub fn release(&self, adoption: AdoptionId) -> Released {
        let removed = self.adoptions.lock().unwrap().remove(&adoption);
        let released = removed.is_some();
        if let Some(record) = removed {
            record.cleanup.dispose();
        }
        Released { released }
    }

    pub async fn run(
        &self,
        request: RunCall,
        cancelled: CancelledFn,
    ) -> Result<ToolResult, ToolError> {
        self.run_inner(request, cancelled, RunDispatch::Bare).await
    }

    pub async fn resolve_write(
        &self,
        request: ResolveWrite,
        cancelled: CancelledFn,
    ) -> Result<ToolCall, ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let handler = self.adopted(&request.adoption, &request.call.name)?;
        let cancel = self.closed.child_token();
        let _finish = cancel.clone().drop_guard();
        let task_cancel = cancel.clone();
        call_until_cancelled(cancelled, cancel.clone(), async move {
            handler
                .handler
                .resolve_write(request.call, task_cancel)
                .await
        })
        .await
        .map_err(tool_failure)
    }

    pub fn ordering(
        &self,
        adoption: AdoptionId,
        call: ToolCall,
    ) -> Result<ToolConcurrency, ToolError> {
        let handler = self.adopted(&adoption, &call.name)?;
        Ok(handler.handler.concurrency(&call))
    }

    pub fn claim(&self, ctx: &Ctx, request: ClaimCalls) -> Result<Claimed, ToolError> {
        self.claim_inner(ctx, request, &ToolCallPublication::default())
    }

    pub fn release_claims(&self, request: ReleaseClaims) {
        let dropped = {
            let mut claims = self.claims.lock().unwrap();
            request
                .call_ids
                .into_iter()
                .filter_map(|call_id| {
                    claims.remove(&(
                        request.branch_id.clone(),
                        request.request_id.clone(),
                        call_id,
                    ))
                })
                .collect::<Vec<_>>()
        };
        for entry in dropped {
            entry.cleanup.dispose();
        }
    }
}

impl ToolRegistry {
    pub fn register_contribution(
        registry: &Self,
        ctx: &Ctx,
        tool: ToolContribution,
    ) -> Result<(), Error> {
        registry
            .insert_tool(ctx, tool)
            .map_err(|error| match error {
                ToolError::Invalid { message } | ToolError::Duplicate { message } => {
                    AgentError::InvalidInput(message).into()
                }
                other => Error::msg(other.to_string()),
            })
    }

    pub fn register_source(
        registry: &Self,
        ctx: &Ctx,
        name: impl Into<String>,
        source: Arc<dyn ToolProvider>,
    ) -> Result<(), Error> {
        Self::insert_source(
            registry,
            ctx,
            name.into(),
            Provider {
                source,
                activation: None,
            },
        )
    }

    pub fn register_lazy_source(
        registry: &Self,
        ctx: &Ctx,
        name: &str,
        source: Arc<dyn ToolProvider>,
        tool: &str,
        start: impl Fn() -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Result<(), Error> {
        let activation = Some(Activation {
            tool: tool.into(),
            start: Arc::new(start),
        });
        Self::insert_source(registry, ctx, name.into(), Provider { source, activation })
    }

    fn insert_source(
        registry: &Self,
        ctx: &Ctx,
        name: String,
        source: Provider,
    ) -> Result<(), Error> {
        if registry.closed.is_cancelled() {
            return Err(AgentError::Closed("toolRegistry".into()).into());
        }
        if !valid_tool_name(&name) {
            return Err(invalid(format!(
                "tool source name {name} must match [A-Za-z0-9_-]{{1,64}}"
            )));
        }
        registry.providers.register(ctx, name, source).map(|_| ())
    }

    pub(crate) fn owners_of(
        registry: &Self,
        name: &str,
    ) -> Option<(ToolDefinition, Vec<(String, String)>)> {
        registry.refresh();
        let sources = registry.sources.lock().unwrap();
        let declared = registry.with_configured(|names| registry.declared(&sources, names));
        let definition = declared.iter().find(|tool| tool.name == name)?.clone();
        let owners = crate::tool_registry::mcp_names::identity(&definition)
            .map(|(server, original)| {
                sources
                    .current
                    .values()
                    .flat_map(|set| {
                        set.tools
                            .iter()
                            .filter(|tool| {
                                crate::tool_registry::mcp_names::identity(&tool.definition)
                                    == Some((server, original))
                            })
                            .map(|tool| (set.key.clone(), tool.definition.name.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some((definition, owners))
    }

    pub(crate) fn source_of(registry: &Self, name: &str) -> Option<String> {
        registry
            .sources
            .lock()
            .unwrap()
            .current
            .values()
            .find(|set| set.tools.iter().any(|tool| tool.definition.name == name))
            .map(|set| set.key.clone())
    }

    pub(crate) fn adoption_source_tools(
        registry: &Self,
        adoption: &str,
    ) -> Vec<(String, ToolDefinition)> {
        let adoptions = registry.adoptions.lock().unwrap();
        let Some(record) = adoptions.get(adoption) else {
            return Vec::new();
        };
        record
            .sets
            .iter()
            .flat_map(|set| {
                set.tools
                    .iter()
                    .map(|tool| (set.key.clone(), tool.definition.clone()))
            })
            .collect()
    }

    pub(crate) fn admission_info(
        registry: &Self,
        adoption: &str,
        call: &ToolCall,
        context: &ToolExecutionContext,
    ) -> Result<ToolAdmissionInfo, ToolError> {
        let handler = registry.adopted(adoption, &call.name)?;
        Ok(ToolAdmissionInfo {
            risk: handler
                .handler
                .risk(call)
                .map(str::to_owned)
                .or_else(|| handler.definition.risk.clone()),
            approval_env: handler.handler.approval_env(call, context),
            mcp_origin: handler.handler.mcp_origin(),
            mcp_owner: handler.handler.mcp_owner(),
        })
    }

    pub(crate) fn claim_in_batch(
        registry: &Self,
        ctx: &Ctx,
        request: ClaimCalls,
        publication: &ToolCallPublication,
    ) -> Result<Claimed, ToolError> {
        registry.claim_inner(ctx, request, publication)
    }

    pub(crate) async fn run_in_batch(
        registry: &Self,
        request: RunCall,
        cancelled: CancelledFn,
        publication: Option<ToolCallPublication>,
    ) -> Result<ToolResult, ToolError> {
        registry
            .run_inner(request, cancelled, RunDispatch::InBatch(publication))
            .await
    }

    fn insert_tool(&self, ctx: &Ctx, tool: ToolContribution) -> Result<(), ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let name = tool.definition.name.clone();
        if !valid_tool_name(&name) {
            return Err(ToolError::Invalid {
                message: format!("invalid tool name {name}"),
            });
        }
        if self.is_host(&name) {
            return Err(ToolError::Invalid {
                message: format!("tool {name} is a host tool"),
            });
        }
        if let Some(metadata) = tool.definition.metadata.as_ref() {
            let mut declared = Vec::new();
            if metadata.mcp_server_id.is_some() {
                declared.push("mcpServerId");
            }
            if metadata.mcp_original_tool_name.is_some() {
                declared.push("mcpOriginalToolName");
            }
            if !declared.is_empty() {
                return Err(ToolError::Invalid {
                    message: format!(
                        "tool {name} declares {}; MCP identity is supplied by the host's MCP session",
                        declared.join(" and ")
                    ),
                });
            }
        }
        self.tools
            .register(ctx, name, Arc::new(tool))
            .map(|_| ())
            .map_err(|error| match error.kind() {
                Some(ErrorKind::PluginFailed(_)) => ToolError::Duplicate {
                    message: error.to_string(),
                },
                _ => ToolError::Closed {
                    message: error.to_string(),
                },
            })
    }

    fn claim_inner(
        &self,
        ctx: &Ctx,
        request: ClaimCalls,
        publication: &ToolCallPublication,
    ) -> Result<Claimed, ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let resolved: Vec<(&ToolCall, Arc<ToolContribution>)> = request
            .calls
            .iter()
            .map(|call| {
                self.adopted(&request.adoption, &call.name)
                    .map(|handler| (call, handler))
            })
            .collect::<Result<_, _>>()?;
        let mut claimed = Vec::new();
        let mut inserted = Vec::new();
        for (call, handler) in resolved {
            if let Some(claim) = handler
                .handler
                .claim_in_batch(call, &request.context, publication)
            {
                let seq = self.claim_seq.fetch_add(1, Ordering::Relaxed);
                let key = (
                    request.context.branch_id.clone(),
                    request.context.request_id.clone(),
                    call.id.clone(),
                );
                let claims = Arc::downgrade(&self.claims);
                let remove_key = key.clone();
                let disposer = match ctx.effect(move || async move {
                    if let Some(claims) = claims.upgrade() {
                        let dropped = remove_claim_seqs(&claims, &[(remove_key, seq)]);
                        drop(dropped);
                    }
                    Ok(())
                }) {
                    Ok(disposer) => disposer,
                    Err(error) => {
                        drop(claim);
                        let dropped = remove_claim_seqs(&self.claims, &inserted);
                        for entry in dropped {
                            entry.cleanup.dispose();
                        }
                        return Err(ToolError::Closed {
                            message: error.to_string(),
                        });
                    }
                };
                let entry = ClaimEntry {
                    seq,
                    claim,
                    cleanup: EffectCleanup {
                        handle: ctx.handle().clone(),
                        disposer,
                    },
                };
                let displaced = {
                    let mut claims = self.claims.lock().unwrap();
                    if self.closed.is_cancelled() {
                        drop(claims);
                        entry.cleanup.dispose();
                        let dropped = remove_claim_seqs(&self.claims, &inserted);
                        for entry in dropped {
                            entry.cleanup.dispose();
                        }
                        return Err(ToolError::Closed {
                            message: "toolRegistry is closed".into(),
                        });
                    }
                    claims.insert(key.clone(), entry)
                };
                if let Some(displaced) = displaced {
                    displaced.cleanup.dispose();
                }
                inserted.push((key, seq));
                claimed.push(call.id.clone());
            }
        }
        Ok(Claimed { claimed })
    }

    async fn run_inner(
        &self,
        request: RunCall,
        cancelled: CancelledFn,
        dispatch: RunDispatch,
    ) -> Result<ToolResult, ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let handler = self.adopted(&request.adoption, &request.call.name)?;
        let claim = self.claims.lock().unwrap().remove(&(
            request.caller.branch_id.clone(),
            request.caller.request_id.clone(),
            request.call.id.clone(),
        ));
        let claim = claim.map(|entry| {
            entry.cleanup.dispose();
            entry.claim
        });
        let cancel = self.closed.child_token();
        let _finish = cancel.clone().drop_guard();
        let context = request.caller;
        let call = request.call;
        let task_cancel = cancel.clone();
        call_until_cancelled(cancelled, cancel.clone(), async move {
            match (claim, dispatch) {
                (Some(claim), _) => claim.dispatch(call, context, task_cancel).await,
                (None, RunDispatch::Bare) => {
                    handler.handler.execute(call, context, task_cancel).await
                }
                (None, RunDispatch::InBatch(publication)) => {
                    handler
                        .handler
                        .execute_in_batch(call, context, task_cancel, publication)
                        .await
                }
            }
        })
        .await
        .map_err(tool_failure)
    }

    fn adopted(&self, adoption: &str, name: &str) -> Result<Arc<ToolContribution>, ToolError> {
        self.adoptions
            .lock()
            .unwrap()
            .get(adoption)
            .ok_or_else(|| ToolError::Invalid {
                message: format!("unknown tool adoption {adoption}"),
            })?
            .tools
            .get(name)
            .cloned()
            .ok_or_else(|| ToolError::Invalid {
                message: format!("Unknown tool: {name}"),
            })
    }

    fn effective_mode_for(&self, configured: Option<&[String]>) -> ToolMode {
        let mode = self.mode();
        let Some(entry) = mode.entry_tool() else {
            return ToolMode::Normal;
        };
        let mounted = self.mounted(entry, configured)
            && (self.is_host(entry) || self.tools.get(entry).is_some());
        if mounted {
            return mode;
        }
        let provided = !self.excluded.contains(entry)
            && self.sources.lock().unwrap().current.values().any(|set| {
                !follows_mounts(&set.key)
                    && set.tools.iter().any(|tool| tool.definition.name == entry)
            });
        if provided { mode } else { ToolMode::Normal }
    }

    fn declarations_for(&self, configured: Option<&[String]>) -> Declarations {
        self.refresh();
        let sources = self.sources.lock().unwrap();
        let tools = self.declared(&sources, configured);
        Declarations {
            tools,
            sources: sources
                .current
                .values()
                .filter(|set| {
                    !follows_mounts(&set.key)
                        || set
                            .tools
                            .iter()
                            .any(|tool| self.mounted(&tool.definition.name, configured))
                })
                .map(|set| ToolSourceVersion {
                    key: set.key.clone(),
                    version: set.version.clone(),
                })
                .collect(),
        }
    }

    fn adopt_for(
        &self,
        ctx: &Ctx,
        tools: Vec<ToolDefinition>,
        sources: Vec<ToolSourceVersion>,
        configured: Option<&[String]>,
    ) -> Result<Adoption, ToolError> {
        if self.closed.is_cancelled() {
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        let mut sets = Vec::with_capacity(sources.len());
        for source in &sources {
            let set = self
                .source_set(&source.key, &source.version)
                .ok_or_else(|| ToolError::Unavailable {
                    message: format!(
                        "tool source {}@{} is unavailable",
                        source.key, source.version
                    ),
                })?;
            if follows_mounts(&set.key)
                && set
                    .tools
                    .iter()
                    .any(|tool| !self.mounted(&tool.definition.name, configured))
            {
                return Err(ToolError::Invalid {
                    message: format!("tool source {} is not mounted", set.key),
                });
            }
            sets.push(set);
        }
        let mut handlers = HashMap::with_capacity(tools.len());
        for definition in &tools {
            let handler = self
                .fixed_tool(&definition.name)
                .filter(|_| self.mounted(&definition.name, configured))
                .filter(|candidate| candidate.definition == *definition)
                .or_else(|| {
                    sets.iter()
                        .flat_map(|set| set.tools.iter())
                        .find(|candidate| candidate.definition == *definition)
                        .cloned()
                })
                .ok_or_else(|| ToolError::Invalid {
                    message: format!("tool {} has no handler", definition.name),
                })?;
            handlers.insert(definition.name.clone(), handler);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let adoptions = Arc::downgrade(&self.adoptions);
        let remove_id = id.clone();
        let disposer = ctx
            .effect(move || async move {
                if let Some(adoptions) = adoptions.upgrade() {
                    let removed = adoptions.lock().unwrap().remove(&remove_id);
                    drop(removed);
                }
                Ok(())
            })
            .map_err(|error| ToolError::Closed {
                message: error.to_string(),
            })?;
        let cleanup = EffectCleanup {
            handle: ctx.handle().clone(),
            disposer,
        };
        let mut adoptions = self.adoptions.lock().unwrap();
        if self.closed.is_cancelled() {
            drop(adoptions);
            cleanup.dispose();
            return Err(ToolError::Closed {
                message: "toolRegistry is closed".into(),
            });
        }
        adoptions.insert(
            id.clone(),
            AdoptionRecord {
                tools: handlers,
                sets,
                cleanup,
            },
        );
        drop(adoptions);
        Ok(Adoption { adoption: id })
    }

    fn declared(&self, sources: &Sources, configured: Option<&[String]>) -> Vec<ToolDefinition> {
        let mounted: Vec<Arc<ToolContribution>> = match configured {
            Some(names) => names
                .iter()
                .filter(|name| !self.excluded.contains(*name))
                .filter_map(|name| {
                    self.fixed_tool(name).or_else(|| {
                        sources
                            .current
                            .get(&format!("{CONTRIBUTED}:{name}"))
                            .and_then(|set| set.tools.first().cloned())
                    })
                })
                .collect(),
            None => self
                .host
                .iter()
                .cloned()
                .chain(
                    sources
                        .current
                        .values()
                        .filter(|set| is_contributed(&set.key))
                        .flat_map(|set| set.tools.iter().cloned()),
                )
                .filter(|tool| !self.excluded.contains(&tool.definition.name))
                .collect(),
        };
        let other = sources
            .current
            .values()
            .filter(|set| !is_contributed(&set.key))
            .flat_map(|set| {
                set.tools
                    .iter()
                    .filter(move |tool| {
                        !follows_mounts(&set.key) || self.mounted(&tool.definition.name, configured)
                    })
                    .cloned()
            })
            .filter(|tool| !self.excluded.contains(&tool.definition.name));
        mounted
            .into_iter()
            .chain(other)
            .map(|tool| tool.definition.clone())
            .collect()
    }

    fn mounted(&self, name: &str, configured: Option<&[String]>) -> bool {
        !self.excluded.contains(name)
            && configured.is_none_or(|names| names.iter().any(|mounted| mounted == name))
    }

    fn is_host(&self, name: &str) -> bool {
        self.host.iter().any(|tool| tool.definition.name == name)
    }

    fn fixed_tool(&self, name: &str) -> Option<Arc<ToolContribution>> {
        if self.excluded.contains(name) {
            return None;
        }
        self.host
            .iter()
            .find(|tool| tool.definition.name == name)
            .cloned()
    }

    fn effective_of(&self, declared: &[ToolDefinition]) -> ToolMode {
        let mode = self.mode();
        match mode.entry_tool() {
            Some(entry) if declared.iter().any(|tool| tool.name == entry) => mode,
            _ => ToolMode::Normal,
        }
    }

    fn source_set(&self, key: &str, version: &str) -> Option<Arc<ToolSourceSet>> {
        let sources = self.sources.lock().unwrap();
        match sources.current.get(key) {
            Some(set) if set.version == version => Some(set.clone()),
            _ => sources
                .replaced
                .get(&(key.to_owned(), version.to_owned()))
                .and_then(Weak::upgrade),
        }
    }

    fn contributed_sets(&self) -> Vec<Arc<ToolSourceSet>> {
        let registered: Vec<_> = self
            .tools
            .all()
            .into_iter()
            .filter(|registration| !self.excluded.contains(&registration.name))
            .collect();
        let mut missing = self.missing.lock().unwrap();
        for name in self.configured.iter().flatten() {
            let absent = !self.is_host(name)
                && !registered
                    .iter()
                    .any(|registration| registration.name == *name);
            if !absent {
                missing.remove(name);
            } else if missing.insert(name.clone()) {
                tracing::info_span!(
                    "tool.attach",
                    session_id = %self.session_id,
                    outcome = %format_args!("unavailable:{name}"),
                )
                .in_scope(|| tracing::debug!(tool = name, "no part has registered the tool"));
            }
        }
        let mut offered = self.offered.lock().unwrap();
        offered.retain(|name, _| {
            registered
                .iter()
                .any(|registration| registration.name == *name)
        });
        registered
            .into_iter()
            .map(|registration| {
                let name = registration.name.clone();
                let current = offered
                    .get(&name)
                    .is_some_and(|last| Arc::ptr_eq(&last.registration, &registration));
                if !current {
                    let set = Arc::new(ToolSourceSet {
                        key: format!("{CONTRIBUTED}:{name}"),
                        version: uuid::Uuid::new_v4().to_string(),
                        tools: vec![registration.value.clone()],
                    });
                    offered.insert(name.clone(), Offered { registration, set });
                }
                offered[&name].set.clone()
            })
            .collect()
    }

    fn refresh(&self) {
        let _serial = self.refreshing.lock().unwrap();
        let registered: HashSet<String> = self
            .tools
            .all()
            .iter()
            .map(|registration| registration.name.clone())
            .collect();
        let providers = self.providers.all();
        let offered: Vec<(&str, BTreeMap<String, Arc<ToolSourceSet>>)> =
            std::iter::once((CONTRIBUTED, self.contributed_sets()))
                .chain(
                    providers
                        .iter()
                        .map(|provider| (provider.name.as_str(), provider.value.source.sets())),
                )
                .map(|(name, sets)| {
                    let sets = sets.into_iter().map(|set| (set.key.clone(), set));
                    (name, sets.collect())
                })
                .collect();
        let mut sources = self.sources.lock().unwrap();
        let mut statuses = self.state.borrow().clone();
        let withdrawn: Vec<String> = sources
            .current
            .keys()
            .filter(|key| {
                !offered
                    .iter()
                    .any(|(name, sets)| owns(name, key) && sets.contains_key(*key))
            })
            .cloned()
            .collect();
        for key in withdrawn {
            let set = sources.current.remove(&key).expect("current key");
            sources
                .replaced
                .insert((key, set.version.clone()), Arc::downgrade(&set));
        }
        statuses
            .0
            .retain(|key, _| offered.iter().any(|(_, sets)| sets.contains_key(key)));
        let mut progressed = true;
        while progressed {
            progressed = false;
            for (name, set) in offered
                .iter()
                .flat_map(|(name, sets)| sets.values().map(move |set| (*name, set)))
            {
                let key = set.key.clone();
                if sources
                    .current
                    .get(&key)
                    .is_some_and(|current| current.version == set.version)
                {
                    continue;
                }
                match self.validate(name, &sources, &registered, set) {
                    Ok(()) => {
                        progressed = true;
                        if let Some(old) = sources.current.insert(key.clone(), set.clone()) {
                            sources
                                .replaced
                                .insert((key.clone(), old.version.clone()), Arc::downgrade(&old));
                        }
                        sources.held.insert((key.clone(), set.version.clone()));
                        statuses.0.insert(
                            key,
                            ToolSourceStatus {
                                adopted: Some(set.version.clone()),
                                rejected: None,
                            },
                        );
                    }
                    Err(reason) => {
                        let rejection = ToolSourceRejection {
                            version: set.version.clone(),
                            reason,
                        };
                        let status = statuses.0.entry(key.clone()).or_default();
                        if status.rejected.as_ref() != Some(&rejection) {
                            tracing::warn!(
                                key,
                                version = set.version,
                                reason = rejection.reason,
                                "tool source rejected"
                            );
                            status.rejected = Some(rejection);
                        }
                    }
                }
            }
        }
        sources.replaced.retain(|_, set| set.strong_count() > 0);
        drop(sources);
        self.state.send_if_modified(|state| {
            let modified = *state != statuses;
            *state = statuses;
            modified
        });
    }

    fn validate(
        &self,
        name: &str,
        sources: &Sources,
        registered: &HashSet<String>,
        set: &ToolSourceSet,
    ) -> Result<(), String> {
        if !owns(name, &set.key) {
            return Err(format!("key {} does not belong to source {name}", set.key));
        }
        if sources
            .held
            .contains(&(set.key.clone(), set.version.clone()))
        {
            return Err(format!("version {} was already used", set.version));
        }
        let mut names = HashSet::new();
        for tool in &set.tools {
            let tool_name = &tool.definition.name;
            if !valid_tool_name(tool_name) {
                return Err(format!("invalid tool name {tool_name}"));
            }
            if !names.insert(tool_name.as_str()) {
                return Err(format!("duplicate tool {tool_name}"));
            }
            let reserved = self.is_host(tool_name) || registered.contains(tool_name);
            if reserved && set.key != format!("{CONTRIBUTED}:{tool_name}") {
                return Err(format!("tool {tool_name} is a fixed tool"));
            }
            if let Some(other) = sources.current.values().find(|other| {
                other.key != set.key
                    && other
                        .tools
                        .iter()
                        .any(|tool| tool.definition.name == *tool_name)
            }) {
                return Err(format!("tool {tool_name} is provided by {}", other.key));
            }
        }
        Ok(())
    }
}

fn remove_claim_seqs(
    claims: &Mutex<HashMap<ClaimKey, ClaimEntry>>,
    keys: &[(ClaimKey, u64)],
) -> Vec<ClaimEntry> {
    let mut guard = claims.lock().unwrap();
    let mut dropped = Vec::new();
    for (key, seq) in keys {
        if guard.get(key).is_some_and(|entry| entry.seq == *seq)
            && let Some(entry) = guard.remove(key)
        {
            dropped.push(entry);
        }
    }
    dropped
}

fn tool_failure(error: HostError) -> ToolError {
    match error {
        HostError::Cancelled(reason) if reason == CAPABILITY_RELOADING => {
            ToolError::Reloading { message: reason }
        }
        HostError::Failed {
            kind: HostErrorKind::OwnerClosed,
            message,
            ..
        } => ToolError::Reloading { message },
        HostError::Cancelled(message) => ToolError::Cancelled { message },
        HostError::Failed { message, .. } => ToolError::ExecutionFailed {
            message,
            cause_code: None,
            cause_data: None,
        },
    }
}

fn invalid(message: String) -> Error {
    AgentError::InvalidInput(message).into()
}

fn follows_mounts(key: &str) -> bool {
    key == "web" || is_contributed(key)
}

pub fn is_contributed(key: &str) -> bool {
    owns(CONTRIBUTED, key)
}

fn owns(name: &str, key: &str) -> bool {
    key == name
        || key
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(':'))
}

pub(crate) fn source_key_matches(key: &str, server: &str) -> bool {
    key == format!("mcp:{server}")
        || temporary_source_key(server).is_some_and(|expected| key == expected)
}

fn temporary_source_key(server: &str) -> Option<String> {
    let (binding, _) = temporary_mcp_server(server)?;
    let id = uuid::Uuid::parse_str(binding).ok()?;
    Some(format!("temporary_mcp_{}:{}", id.simple(), server))
}

pub(crate) fn minted_for_source(key: &str, server: &str, original: &str) -> Option<String> {
    if key == format!("mcp:{server}") {
        return Some(crate::tool_registry::mcp_names::mint(
            server, server, original,
        ));
    }
    let (_, display) = temporary_mcp_server(server)?;
    Some(crate::tool_registry::mcp_names::mint(
        display, server, original,
    ))
}

pub fn valid_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

struct HostTool(Arc<ToolHost>);
impl ToolHandler for HostTool {
    fn resolve_write(&self, call: ToolCall, cancel: CancellationToken) -> HostFuture<'_, ToolCall> {
        let cancelled = crate::host::cancelled_on(&cancel);
        Box::pin(async move { self.0.resolve_write(call, cancelled).await })
    }
    fn concurrency(&self, call: &ToolCall) -> ToolConcurrency {
        self.0.ordering(call.clone())
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let host = self.0.clone();
        let cancelled = crate::host::cancelled_on(&cancel);
        Box::pin(async move { host.execute(call, context, cancelled).await })
    }
}

struct CallbackTool {
    execute: ToolExecuteCallback,
    generation: CancellationToken,
    session_id: String,
    config: Arc<SessionConfig>,
    concurrency: ToolConcurrency,
}

impl ToolHandler for CallbackTool {
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        self.concurrency
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if self.generation.is_cancelled() {
                return Err(HostError::failed(
                    "tool provider generation is unloading; this call was not made. The tool is offered again once its provider is active; a later request uses the current provider.",
                ));
            }
            let call_cancel = cancel.child_token();
            let _finish = call_cancel.clone().drop_guard();
            let request = ForeignToolCall {
                session_id: self.session_id.clone(),
                branch_id: context.branch_id,
                turn_id: context.turn_id,
                call_id: call.id,
                arguments: call.input,
                config: (*self.config).clone(),
            };
            let reply = (self.execute)(request, ToolCancelled::new(call_cancel));
            tokio::select! {
                biased;
                _ = self.generation.cancelled() => Err(HostError::failed(
                    "tool provider generation is unloading; this call may already have taken effect. Check the operation's state before repeating it with the current provider.",
                )),
                result = reply => result.map_err(|error| HostError::failed(error.to_string())),
            }
        })
    }
}

fn visible_under(mode: ToolMode, name: &str) -> bool {
    match mode {
        ToolMode::Normal => !matches!(name, "run_js" | "execute"),
        ToolMode::Codemode => matches!(name, "run_js" | "skill"),
        ToolMode::Shell => matches!(
            name,
            "execute"
                | "ask_user"
                | "request_resource_access"
                | "goal_update"
                | "recall"
                | "read_thread"
        ),
    }
}

pub(crate) fn project(
    mode: ToolMode,
    declared: &[ToolDefinition],
) -> (Vec<ToolDefinition>, Vec<ToolDefinition>) {
    let mode = match mode.entry_tool() {
        Some(entry) if declared.iter().any(|tool| tool.name == entry) => mode,
        _ => ToolMode::Normal,
    };
    let visible = declared
        .iter()
        .filter(|tool| visible_under(mode, &tool.name))
        .cloned()
        .collect();
    let delegated = if mode == ToolMode::Codemode {
        declared
            .iter()
            .filter(|tool| !matches!(tool.name.as_str(), "run_js" | "execute"))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    (visible, delegated)
}

pub fn project_delegated(mode: ToolMode, declared: &[ToolDefinition]) -> Vec<ToolDefinition> {
    project(mode, declared).1
}

pub fn definition(name: &str, description: &str, schema: serde_json::Value) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: description.into(),
        input_schema: serde_json::from_value(schema).expect("built-in schema is valid"),
        source: ToolSource::Builtin,
        risk: None,
        metadata: None,
        file_changes: None,
    }
}

pub struct ToolRegistryPlugin {
    session: InstanceId,
    registry: Key<ToolRegistry>,
    view: Key<ToolSourcesView>,
    host: Key<ToolHost>,
    config: Key<SessionScope>,
    identity: Key<SessionScope>,
    lifecycle: Key<SessionLifecycle>,
}
impl ToolRegistryPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            session: names.instance(dim_agent_runtime::SESSION_GROUP)?,
            registry: names.key()?,
            view: names.key()?,
            host: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            lifecycle: names.key()?,
        })
    }
}
impl DynPlugin for ToolRegistryPlugin {
    fn name(&self) -> &str {
        "ToolRegistry"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.host.erase(),
            self.config.erase(),
            self.identity.erase(),
            self.lifecycle.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let host = ctx.require_at(&self.host)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let identity = ctx.require_at(&self.identity)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let host_tools = host
                .declarations()
                .into_iter()
                .map(|definition| {
                    Arc::new(ToolContribution {
                        definition,
                        handler: Arc::new(HostTool(host.clone())),
                    })
                })
                .collect();
            let mut selected = HashSet::new();
            if let Some(name) = config
                .tools
                .iter()
                .flatten()
                .find(|name| !selected.insert(*name))
            {
                return Err(AgentError::InvalidInput(format!("duplicate tool {name}")).into());
            }
            let generation = ctx.cancellation_token();
            let registry = Arc::new(ToolRegistry {
                host: host_tools,
                host_config: Mutex::default(),
                configured: config.tools.clone(),
                excluded: config.excluded_tools.iter().cloned().collect(),
                tools: Arc::default(),
                providers: Arc::default(),
                offered: Mutex::default(),
                missing: Mutex::default(),
                mode: Mutex::new(config.tool_mode),
                mode_changes: watch::Sender::new(config.tool_mode),
                session_id: identity.session_id().clone(),
                config: config.clone(),
                refreshing: Mutex::default(),
                sources: Mutex::default(),
                state: watch::Sender::new(ToolSourcesState::default()),
                adoptions: Arc::default(),
                claims: Arc::default(),
                claim_seq: AtomicU64::new(0),
                live: Arc::default(),
                closed: generation.clone(),
            });
            let live_ctx = ctx.clone();
            let live_session_id = registry.session_id.clone();
            registry.set_live_emitter(Arc::new(move |snapshot| {
                let data = serde_json::to_value(&snapshot).expect("tool live snapshot is JSON");
                crate::host::session_broadcast::notify(
                    &live_ctx,
                    &live_session_id,
                    crate::host::session_broadcast::SessionNotice {
                        source: TOOL_LIVE_NOTICE_SOURCE.into(),
                        kind: TOOL_LIVE_NOTICE_KIND.into(),
                        data,
                    },
                );
            }));
            let listener = registry.clone();
            if let Some(inheritance) = ctx
                .root_ctx()
                .get::<host_config::SessionInstructionInheritance>()
            {
                let registration = Arc::downgrade(&registry);
                let mut state = registry.host_config.lock().unwrap();
                inheritance
                    .register(
                        &registry.session_id,
                        &mut state,
                        &registry.config,
                        registration,
                    )
                    .map_err(|error| rutis::Error::msg(error.to_string()))?;
                state.inheritance = Some(inheritance);
            }
            ctx.listen::<ToolProviderChanged>()
                .name(tool_provider_changes(self.session))
                .on(move |_, _| {
                    let registry = listener.clone();
                    async move {
                        registry.refresh();
                        Ok(None)
                    }
                })?;
            let mut tools = registry.tools.changes();
            let mut providers = registry.providers.changes();
            let mut modes = registry.mode_changes.subscribe();
            let refresher = registry.clone();
            let emit_ctx = ctx.clone();
            let session = self.session;
            let task = tokio::spawn(async move {
                if !lifecycle.activated().await {
                    return;
                }
                loop {
                    tokio::select! {
                        biased;
                        _ = lifecycle.closing() => return,
                        _ = tools.changed() => {
                            refresher.refresh();
                        }
                        _ = providers.changed() => {
                            refresher.refresh();
                        }
                        changed = modes.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let mode = *modes.borrow_and_update();
                            let _ = emit_ctx.emit(ToolModeChanged {
                                name: tool_mode_changes(session),
                                mode,
                            });
                        }
                    }
                }
            });
            let closing = registry.clone();
            let registration = Arc::downgrade(&closing);
            ctx.effect(move || async move {
                task.abort();
                let _ = task.await;
                closing.seal_live();
                let drained_adoptions = std::mem::take(&mut *closing.adoptions.lock().unwrap());
                let drained_claims = std::mem::take(&mut *closing.claims.lock().unwrap());
                for (_, record) in drained_adoptions {
                    record.cleanup.dispose();
                }
                for (_, entry) in drained_claims {
                    entry.cleanup.dispose();
                }
                let host = closing.host_config.lock().unwrap();
                if let Some(inheritance) = host.inheritance.clone() {
                    inheritance.unregister(&closing.session_id, &registration);
                }
                drop(host);
                Ok(())
            })?;
            registry.refresh();
            let view = Arc::new(ToolSourcesView {
                state: registry.state.subscribe(),
                generation,
            });
            ctx.provide_at(self.view.clone(), view)?;
            ctx.provide_at(self.registry.clone(), registry)?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Noop;

    impl ToolHandler for Noop {
        fn execute(
            &self,
            _: ToolCall,
            _: ToolExecutionContext,
            _: CancellationToken,
        ) -> HostFuture<'_, ToolResult> {
            Box::pin(async { Ok(ToolResult::text("ok")) })
        }
    }

    fn registry(tools: Option<Vec<String>>, excluded_tools: Vec<String>) -> ToolRegistry {
        let config = Arc::new(SessionConfig {
            tools,
            excluded_tools,
            ..Default::default()
        });
        ToolRegistry {
            host: vec![Arc::new(ToolContribution {
                definition: definition("run_js", "code", json!({"type": "object"})),
                handler: Arc::new(Noop),
            })],
            host_config: Mutex::default(),
            configured: config.tools.clone(),
            excluded: config.excluded_tools.iter().cloned().collect(),
            tools: Arc::default(),
            providers: Arc::default(),
            offered: Mutex::default(),
            missing: Mutex::default(),
            mode: Mutex::new(ToolMode::Normal),
            mode_changes: watch::Sender::new(ToolMode::Normal),
            session_id: "session".into(),
            config,
            refreshing: Mutex::default(),
            sources: Mutex::default(),
            state: watch::Sender::new(ToolSourcesState::default()),
            adoptions: Arc::default(),
            claims: Arc::default(),
            claim_seq: AtomicU64::new(0),
            live: Arc::default(),
            closed: CancellationToken::new(),
        }
    }

    fn projected(mode: ToolMode, names: &[&str]) -> (Vec<String>, Vec<String>) {
        let config = Arc::new(SessionConfig {
            tools: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            ..Default::default()
        });
        let registry = ToolRegistry {
            host: names
                .iter()
                .map(|name| {
                    Arc::new(ToolContribution {
                        definition: definition(name, "test", json!({"type": "object"})),
                        handler: Arc::new(Noop),
                    })
                })
                .collect(),
            host_config: Mutex::default(),
            configured: config.tools.clone(),
            excluded: HashSet::new(),
            tools: Arc::default(),
            providers: Arc::default(),
            offered: Mutex::default(),
            missing: Mutex::default(),
            mode: Mutex::new(mode),
            mode_changes: watch::Sender::new(mode),
            session_id: "session".into(),
            config,
            refreshing: Mutex::default(),
            sources: Mutex::default(),
            state: watch::Sender::new(ToolSourcesState::default()),
            adoptions: Arc::default(),
            claims: Arc::default(),
            claim_seq: AtomicU64::new(0),
            live: Arc::default(),
            closed: CancellationToken::new(),
        };
        let names = |definitions: Vec<dim_agent_types::ToolDefinition>| {
            definitions
                .into_iter()
                .map(|tool| tool.name)
                .collect::<Vec<_>>()
        };
        (
            names(registry.visible_declarations()),
            names(registry.delegated_declarations()),
        )
    }

    #[test]
    fn the_mode_projects_the_callable_set() {
        let names = [
            "read",
            "skill",
            "ask_user",
            "goal_update",
            "recall",
            "run_js",
            "execute",
        ];
        assert_eq!(
            projected(ToolMode::Normal, &names),
            (
                vec!["read", "skill", "ask_user", "goal_update", "recall"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                vec![],
            )
        );
        assert_eq!(
            projected(ToolMode::Codemode, &names),
            (
                vec!["skill", "run_js"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                vec!["read", "skill", "ask_user", "goal_update", "recall"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            )
        );
        assert_eq!(
            projected(ToolMode::Shell, &names).0,
            vec!["ask_user", "goal_update", "recall", "execute"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
        assert!(projected(ToolMode::Shell, &names).1.is_empty());
    }

    #[test]
    fn a_mode_whose_entry_tool_is_absent_runs_normal() {
        assert_eq!(
            projected(ToolMode::Shell, &["read", "write"]).0,
            vec![String::from("read"), String::from("write")]
        );
        assert_eq!(
            projected(ToolMode::Codemode, &["read", "write"]).0,
            vec![String::from("read"), String::from("write")]
        );
        assert!(
            projected(ToolMode::Codemode, &["read", "write"])
                .1
                .is_empty()
        );
    }

    #[test]
    fn an_excluded_tool_is_absent_from_the_all_tools_mount() {
        let registry = registry(None, vec!["run_js".into()]);
        assert!(registry.declarations().tools.is_empty());
        assert!(registry.fixed_tool("run_js").is_none());
    }

    #[test]
    fn an_excluded_tool_is_absent_from_an_explicit_mount() {
        let registry = registry(Some(vec!["run_js".into()]), vec!["run_js".into()]);
        assert!(registry.declarations().tools.is_empty());
    }

    #[test]
    fn a_handler_that_says_nothing_is_exclusive() {
        let call = ToolCall {
            id: "call".into(),
            name: "run_js".into(),
            input: JsonObject::new(),
        };
        assert_eq!(Noop.concurrency(&call), ToolConcurrency::Exclusive);
    }

    fn contribution(name: &str, metadata: Option<ToolMetadata>) -> ToolContribution {
        let mut definition = definition(name, "test", json!({"type": "object"}));
        definition.metadata = metadata;
        ToolContribution {
            definition,
            handler: Arc::new(Noop),
        }
    }

    fn invalid_input(error: Error) -> String {
        let kind = error.into_kind();
        let ErrorKind::PluginFailed(source) = kind else {
            panic!("a refused registration is not an InvalidInput: {kind:?}");
        };
        match *source
            .downcast::<AgentError>()
            .expect("the registry's own error")
        {
            AgentError::InvalidInput(message) => message,
            other => panic!("a refused registration is not an InvalidInput: {other}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_registration_that_declares_mcp_identity_is_refused() {
        let root = Ctx::root().unwrap();
        let registry = registry(None, vec![]);
        for (name, declared, metadata) in [
            (
                "forged_server",
                &["mcpServerId"][..],
                ToolMetadata {
                    mcp_server_id: Some("docs".into()),
                    ..Default::default()
                },
            ),
            (
                "forged_original",
                &["mcpOriginalToolName"][..],
                ToolMetadata {
                    mcp_original_tool_name: Some("lookup/item".into()),
                    ..Default::default()
                },
            ),
            (
                "forged_both",
                &["mcpServerId", "mcpOriginalToolName"][..],
                ToolMetadata {
                    mcp_server_id: Some("docs".into()),
                    mcp_original_tool_name: Some("lookup/item".into()),
                    ..Default::default()
                },
            ),
            (
                "forged_empty",
                &["mcpServerId", "mcpOriginalToolName"][..],
                ToolMetadata {
                    mcp_server_id: Some(String::new()),
                    mcp_original_tool_name: Some(String::new()),
                    ..Default::default()
                },
            ),
        ] {
            let message = invalid_input(
                ToolRegistry::register_contribution(
                    &registry,
                    &root,
                    contribution(name, Some(metadata)),
                )
                .unwrap_err(),
            );
            for field in declared {
                assert!(
                    message.contains(field),
                    "the refusal names {field}: {message}"
                );
            }
            let declarations = registry.declarations().tools;
            assert!(
                declarations.iter().all(|tool| tool.name != name),
                "{name} is registered: {declarations:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_registration_without_mcp_identity_is_registered() {
        let root = Ctx::root().unwrap();
        let registry = registry(None, vec![]);
        ToolRegistry::register_contribution(&registry, &root, contribution("plain", None)).unwrap();
        let declarations = registry.declarations().tools;
        assert!(
            declarations.iter().any(|tool| tool.name == "plain"),
            "{declarations:?}"
        );
    }

    #[tokio::test]
    async fn tool_adoptions_keep_independent_mounts_across_registration() {
        let ctx = Ctx::root().unwrap();
        let registry = registry(Some(vec!["run_js".into()]), vec!["blocked".into()]);
        let names = ["late".to_owned(), "blocked".to_owned()];
        let selection = Some(names.as_slice());
        let original = registry.declarations();
        let active = registry
            .adopt(&ctx, original.tools, original.sources)
            .unwrap();
        assert!(registry.declarations_for(selection).tools.is_empty());
        for name in &names {
            ToolRegistry::register_contribution(&registry, &ctx, contribution(name, None)).unwrap();
        }
        let new = registry.declarations_for(selection);
        assert_eq!(new.tools.len(), 1);
        assert_eq!(new.tools[0].name, "late");
        assert_eq!(new.sources.len(), 1);
        assert!(registry.declarations().sources.is_empty());
        let next = registry
            .adopt_for(&ctx, new.tools, new.sources, selection)
            .unwrap();
        let ordering = |adoption: &Adoption, name: &str| {
            registry.ordering(
                adoption.adoption.clone(),
                ToolCall {
                    id: "test".into(),
                    name: name.into(),
                    input: JsonObject::new(),
                },
            )
        };
        assert!(ordering(&active, "run_js").is_ok());
        assert!(ordering(&active, "late").is_err());
        assert!(ordering(&next, "late").is_ok());
        assert!(ordering(&next, "run_js").is_err());
        assert!(ordering(&next, "blocked").is_err());
        assert!(registry.declarations_for(Some(&[])).tools.is_empty());

        struct Web;
        impl ToolProvider for Web {
            fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
                vec![Arc::new(ToolSourceSet {
                    key: "web".into(),
                    version: "1".into(),
                    tools: vec![Arc::new(contribution("web_search", None))],
                })]
            }
        }
        ToolRegistry::register_source(&registry, &ctx, "web", Arc::new(Web)).unwrap();
        let search = ["web_search".to_owned()];
        let enabled = registry.declarations_for(Some(&search));
        assert_eq!(enabled.tools.len(), 1);
        assert_eq!(enabled.tools[0].name, "web_search");
        assert_eq!(enabled.sources.len(), 1);
        assert!(
            registry
                .adopt_for(&ctx, enabled.tools, enabled.sources, Some(&[]))
                .is_err()
        );
        assert!(registry.declarations_for(Some(&[])).sources.is_empty());

        struct Mcp;
        impl ToolProvider for Mcp {
            fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
                vec![Arc::new(ToolSourceSet {
                    key: "mcp:docs".into(),
                    version: "1".into(),
                    tools: vec![Arc::new(contribution(
                        "lookup",
                        Some(ToolMetadata {
                            mcp_server_id: Some("docs".into()),
                            mcp_original_tool_name: Some("lookup".into()),
                            ..Default::default()
                        }),
                    ))],
                })]
            }
        }
        ToolRegistry::register_source(&registry, &ctx, "mcp", Arc::new(Mcp)).unwrap();
        let remaining = registry.declarations_for(Some(&[]));
        assert_eq!(remaining.tools.len(), 1);
        assert_eq!(remaining.tools[0].name, "lookup");
        let external = registry
            .adopt_for(&ctx, remaining.tools, remaining.sources, Some(&[]))
            .unwrap();
        assert!(ordering(&external, "lookup").is_ok());
    }

    #[test]
    fn a_registration_option_names_the_class_and_an_unknown_one_is_refused() {
        let concurrent: Option<ToolRegistrationOptions> =
            serde_json::from_value(json!({ "concurrency": "concurrent" })).unwrap();
        assert_eq!(
            concurrent.unwrap().concurrency,
            Some(ToolConcurrency::Concurrent)
        );
        let empty: Option<ToolRegistrationOptions> = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.unwrap().concurrency, None);
        let none: Option<ToolRegistrationOptions> =
            serde_json::from_value(serde_json::Value::Null).unwrap();
        assert!(none.is_none());
        let exclusive: Option<ToolRegistrationOptions> =
            serde_json::from_value(json!({ "concurrency": "exclusive" })).unwrap();
        assert_eq!(
            exclusive.unwrap().concurrency,
            Some(ToolConcurrency::Exclusive)
        );
        assert!(
            serde_json::from_value::<ToolRegistrationOptions>(json!({ "concurrency": "parallel" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<ToolRegistrationOptions>(json!({ "concurrency": 1 })).is_err()
        );
        assert!(
            serde_json::from_value::<ToolRegistrationOptions>(json!({ "other": true })).is_err()
        );
    }

    #[test]
    fn read_thread_is_visible_in_normal_and_shell_and_delegated_in_codemode() {
        let declared = vec![
            definition("execute", "", json!({})),
            definition("run_js", "", json!({})),
            definition("read_file", "", json!({})),
            definition("read_thread", "", json!({})),
        ];
        let (normal, normal_delegated) = project(ToolMode::Normal, &declared);
        assert!(normal.iter().any(|tool| tool.name == "read_thread"));
        assert!(normal_delegated.is_empty());

        let (shell, shell_delegated) = project(ToolMode::Shell, &declared);
        assert!(shell.iter().any(|tool| tool.name == "read_thread"));
        assert!(!shell.iter().any(|tool| tool.name == "read_file"));
        assert!(shell_delegated.is_empty());

        let (codemode, codemode_delegated) = project(ToolMode::Codemode, &declared);
        assert!(!codemode.iter().any(|tool| tool.name == "read_thread"));
        assert!(
            codemode_delegated
                .iter()
                .any(|tool| tool.name == "read_thread")
        );
    }

    #[test]
    fn live_revisions_advance_on_change_and_empty_reads_do_not_insert_entries() {
        let reg = registry(None, Vec::new());
        let emitted = Arc::new(Mutex::new(Vec::<ToolLiveSnapshot>::new()));
        let sink = emitted.clone();
        reg.set_live_emitter(Arc::new(move |snapshot| {
            sink.lock().unwrap().push(snapshot);
        }));

        let initial = ToolRegistry::try_live_snapshot(&reg, "main").unwrap();
        assert!(initial.revision > 0);
        assert!(initial.waiting.is_empty());
        assert!(initial.batch.is_none());
        assert!(reg.live.lock().unwrap().branches.is_empty());
        assert_eq!(
            ToolRegistry::try_live_snapshot(&reg, "main").unwrap(),
            initial
        );
        assert_eq!(
            ToolRegistry::try_live_snapshot(&reg, "other")
                .unwrap()
                .revision,
            initial.revision
        );
        assert!(reg.live.lock().unwrap().branches.is_empty());

        ToolRegistry::live_waiting_deferred(&reg, "main", "r1", "c1", true).emit();
        ToolRegistry::live_waiting_deferred(&reg, "main", "r1", "c1", true).emit();
        ToolRegistry::live_waiting_deferred(&reg, "main", "r1", "c2", true).emit();
        let events = emitted.lock().unwrap().clone();
        assert_eq!(events.len(), 2);
        assert!(events[0].revision > initial.revision);
        assert!(events[1].revision > events[0].revision);
        assert_eq!(
            events[1].waiting,
            vec![
                ToolLiveWaiting {
                    request_id: "r1".into(),
                    call_id: "c1".into(),
                },
                ToolLiveWaiting {
                    request_id: "r1".into(),
                    call_id: "c2".into(),
                },
            ]
        );
        assert_eq!(
            ToolRegistry::try_live_snapshot(&reg, "main").unwrap(),
            events[1]
        );

        ToolRegistry::live_waiting_deferred(&reg, "main", "r1", "c1", false).emit();
        ToolRegistry::live_waiting_deferred(&reg, "main", "r1", "c2", false).emit();
        let events = emitted.lock().unwrap().clone();
        assert_eq!(events.len(), 4);
        assert!(events[2].revision > events[1].revision);
        assert!(events[3].revision > events[2].revision);
        assert!(events[3].waiting.is_empty());
        assert!(reg.live.lock().unwrap().branches.is_empty());
        assert_eq!(
            ToolRegistry::try_live_snapshot(&reg, "main").unwrap(),
            events[3]
        );
        assert!(reg.live.lock().unwrap().branches.is_empty());

        let before_seal = events[3].revision;
        reg.seal_live();
        assert!(ToolRegistry::try_live_snapshot(&reg, "main").is_none());
        ToolRegistry::live_waiting_deferred(&reg, "main", "r2", "c3", true).emit();
        assert_eq!(emitted.lock().unwrap().len(), 4);

        let replacement = registry(None, Vec::new());
        let fresh = ToolRegistry::try_live_snapshot(&replacement, "main").unwrap();
        assert!(fresh.revision > before_seal);
        assert!(fresh.waiting.is_empty());
        assert!(fresh.batch.is_none());
        assert!(replacement.live.lock().unwrap().branches.is_empty());
    }

    #[test]
    fn live_batch_merges_segments_approvals_and_ask_user_into_three_phases() {
        let reg = registry(None, Vec::new());
        let emitted = Arc::new(Mutex::new(Vec::<ToolLiveSnapshot>::new()));
        let sink = emitted.clone();
        reg.set_live_emitter(Arc::new(move |snapshot| {
            sink.lock().unwrap().push(snapshot);
        }));

        ToolRegistry::start_live_batch(
            &reg,
            "main",
            "r1".into(),
            "e1".into(),
            vec![
                LiveBatchEntry {
                    call_id: "x0".into(),
                    segment: 0,
                    is_ask_user: false,
                },
                LiveBatchEntry {
                    call_id: "x1".into(),
                    segment: 1,
                    is_ask_user: false,
                },
                LiveBatchEntry {
                    call_id: "c2".into(),
                    segment: 2,
                    is_ask_user: false,
                },
                LiveBatchEntry {
                    call_id: "q3".into(),
                    segment: 2,
                    is_ask_user: true,
                },
            ],
        );
        let phases = |snap: &ToolLiveSnapshot| -> Vec<ToolLivePhase> {
            snap.batch
                .as_ref()
                .unwrap()
                .calls
                .iter()
                .map(|c| c.phase)
                .collect()
        };
        assert_eq!(
            phases(&emitted.lock().unwrap()[0]),
            vec![
                ToolLivePhase::Active,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::live_batch_approval(&reg, "main", "r1", "x0", true);
        assert_eq!(emitted.lock().unwrap().len(), 2);
        assert_eq!(
            phases(&emitted.lock().unwrap()[1]),
            vec![
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::live_batch_approval(&reg, "main", "r1", "c2", true);
        ToolRegistry::live_batch_approval(&reg, "main", "r1", "c2", false);
        assert_eq!(
            emitted.lock().unwrap().len(),
            2,
            "approval changes behind the head segment emit no snapshot"
        );

        ToolRegistry::live_batch_approval(&reg, "main", "r1", "x0", false);
        assert_eq!(emitted.lock().unwrap().len(), 3);
        assert_eq!(
            phases(&emitted.lock().unwrap()[2]),
            vec![
                ToolLivePhase::Active,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::end_live_batch_call(&reg, "main", "e1", 1);
        assert_eq!(emitted.lock().unwrap().len(), 4);
        assert_eq!(
            phases(&emitted.lock().unwrap()[3]),
            vec![
                ToolLivePhase::Active,
                ToolLivePhase::Ended,
                ToolLivePhase::Pending,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::end_live_batch_call(&reg, "main", "e1", 0);
        assert_eq!(emitted.lock().unwrap().len(), 5);
        assert_eq!(
            phases(&emitted.lock().unwrap()[4]),
            vec![
                ToolLivePhase::Ended,
                ToolLivePhase::Ended,
                ToolLivePhase::Active,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::end_live_batch_call(&reg, "main", "e1", 2);
        assert_eq!(emitted.lock().unwrap().len(), 6);
        assert_eq!(
            phases(&emitted.lock().unwrap()[5]),
            vec![
                ToolLivePhase::Ended,
                ToolLivePhase::Ended,
                ToolLivePhase::Ended,
                ToolLivePhase::Pending,
            ]
        );

        ToolRegistry::end_live_batch_call(&reg, "main", "e1", 3);
        let events = emitted.lock().unwrap().clone();
        assert_eq!(events.len(), 7);
        assert!(events[6].batch.is_none());
        assert!(reg.live.lock().unwrap().branches.is_empty());
        assert_eq!(
            ToolRegistry::try_live_snapshot(&reg, "main").unwrap(),
            events[6]
        );
        for pair in events.windows(2) {
            assert!(pair[1].revision > pair[0].revision);
        }

        ToolRegistry::start_live_batch(
            &reg,
            "main",
            "r2".into(),
            "e2".into(),
            vec![
                LiveBatchEntry {
                    call_id: "a".into(),
                    segment: 0,
                    is_ask_user: false,
                },
                LiveBatchEntry {
                    call_id: "b".into(),
                    segment: 0,
                    is_ask_user: false,
                },
            ],
        );
        reg.seal_live();
        let events = emitted.lock().unwrap().clone();
        assert_eq!(events.len(), 9);
        assert!(events[7].batch.is_some());
        assert!(events[8].batch.is_none());
        assert!(events[8].waiting.is_empty());
        assert!(events[8].revision > events[7].revision);
        assert!(ToolRegistry::try_live_snapshot(&reg, "main").is_none());
        ToolRegistry::end_live_batch_call(&reg, "main", "e2", 0);
        assert_eq!(emitted.lock().unwrap().len(), 9);
    }
}
