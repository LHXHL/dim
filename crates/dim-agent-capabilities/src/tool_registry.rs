//! The Session's tools: the fixed table of host tools from
//! `SessionConfig.tools`, the tools parts register and the dynamic sets of
//! the tool sources parts register, see
//! `docs/architecture/rust-agent/plugins/ToolTable.md`. A part in any
//! language registers a tool here; a registration is withdrawn when its part
//! unloads ([rutis usage R6](../../../docs/design/rutis-usage.md#r6-contributions-register-with-their-owner)).
use crate::host::*;
use dim_agent_runtime::{
    AgentError, Names, Registration, Registrations, SessionLifecycle, SessionScope,
};
use dim_agent_types::*;
use rutis::host::{BoxFuture, CallError, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error, Event};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// A provider updated its sets; emitted under its Session's
/// [`tool_provider_changes`] name.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolProviderChanged {
    /// The Session's [`tool_provider_changes`] name; picks the name only.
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

/// The private name a Session's tool providers announce changes under. The
/// bus is flat, so the name carries the Session instance; callers use this
/// constructor rather than spelling the name.
pub fn tool_provider_changes(session: InstanceId) -> String {
    format!("dim/tools/{session}/provider-changed")
}

/// Whether a call may run beside the other calls of its batch.
///
/// The class decides execution order only: a `Concurrent` call shares its
/// step with the calls around it, and an `Exclusive` call runs alone, after
/// every call of an earlier step settled. It never grants permission, and it
/// never reaches a model request or a persisted declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolConcurrency {
    Concurrent,
    Exclusive,
}

/// Tracks when the Timeline publishes the batch that owns a tool call.
#[derive(Clone, Default)]
pub struct ToolCallPublication {
    position: watch::Sender<Option<BatchPosition>>,
    immediate: bool,
}

#[derive(Clone)]
struct BatchPosition {
    sequence: u64,
    timeline: dim_agent_runtime::Timeline,
}

impl ToolCallPublication {
    /// A receipt for a claim made outside a batch: the registering part needs
    /// no publication to release it.
    pub(crate) fn published_now() -> Self {
        Self {
            position: watch::channel(None).0,
            immediate: true,
        }
    }

    pub(crate) fn assign(&self, timeline: &dim_agent_runtime::Timeline, sequence: u64) {
        let previous = self.position.send_replace(Some(BatchPosition {
            sequence,
            timeline: timeline.clone(),
        }));
        assert!(previous.is_none(), "a batch is assigned once");
    }

    pub fn is_published(&self) -> bool {
        self.immediate
            || self
                .position
                .borrow()
                .as_ref()
                .is_some_and(|batch| batch.timeline.publication_state().published >= batch.sequence)
    }

    /// Resolves at this batch's publication, or returns false if its Timeline closes first.
    pub async fn published(&self) -> bool {
        if self.immediate {
            return true;
        }
        let mut assigned = self.position.subscribe();
        let batch = match assigned.wait_for(Option::is_some).await {
            Ok(position) => position.clone().expect("assigned batch"),
            Err(_) => return false,
        };
        batch.timeline.published(batch.sequence).await.is_ok()
    }
}

/// A listener's own failure; it does not undo the source status.
#[derive(Debug, Clone, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[error("{code}: {message}")]
pub struct ToolListenerError {
    pub code: String,
    pub message: String,
}

impl From<CallError> for ToolListenerError {
    fn from(error: CallError) -> Self {
        Self {
            code: "failed".into(),
            message: error.message().into(),
        }
    }
}

/// A registered tool's execute callback: the call and the execution
/// context. Cancelling the call drops its future.
pub type ExecuteCallback = Arc<
    dyn Fn(
            ToolCall,
            ToolExecutionContext,
        ) -> BoxFuture<'static, Result<ToolResult, ToolCallbackError>>
        + Send
        + Sync,
>;

/// A registered tool's claim callback: whether the call needs a
/// registration before it is published.
pub type ClaimCallback = Arc<
    dyn Fn(ToolCall, ToolExecutionContext) -> BoxFuture<'static, Result<bool, ToolCallbackError>>
        + Send
        + Sync,
>;

pub trait ToolHandler: Send + Sync + 'static {
    /// Resolve a filesystem write's target without effects before admission.
    fn resolve_write(&self, call: ToolCall, _: CancellationToken) -> HostFuture<'_, ToolCall> {
        Box::pin(async move { Ok(call) })
    }
    /// The risk Approval admits this call under; `None` admits it under the
    /// definition's risk.
    fn risk(&self, _: &ToolCall) -> Option<&'static str> {
        None
    }
    /// Whether this call may run beside other calls of its batch.
    ///
    /// The default is [`ToolConcurrency::Exclusive`]: a handler that says
    /// nothing keeps the order the model wrote it in, which is what a call
    /// whose effects nobody declared needs.
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        ToolConcurrency::Exclusive
    }
    /// Takes whatever a client must be able to reach once the call is
    /// published, before Loop publishes it. The default takes nothing: a
    /// handler whose effects begin at [`Self::execute`] needs no claim.
    ///
    /// ToolBinding holds the claim with the request's tool snapshot, so a path
    /// that never dispatches releases it by drop. [`ToolClaim::dispatch`]
    /// receives the call as resolved and approved.
    ///
    /// A call is claimed once: Loop claims each call of a batch once, before it
    /// appends `step/tool-call`. ToolBinding keeps one guard per call id, so a
    /// second claim that returns a guard replaces the first rather than adding
    /// one; a claim that returns `None` leaves the first in place.
    fn claim(&self, _: &ToolCall, _: &ToolExecutionContext) -> Option<Box<dyn ToolClaim>> {
        None
    }
    /// Claims a call before append with a receipt for its batch's publication.
    fn claim_in_batch(
        &self,
        call: &ToolCall,
        context: &ToolExecutionContext,
        _: &ToolCallPublication,
    ) -> Option<Box<dyn ToolClaim>> {
        self.claim(call, context)
    }
    /// A registration's own claim callback, when the tool came from another
    /// language. The registry's `claim` operation runs it; this guard-based
    /// claim path serves a handler that takes an object.
    fn foreign_claim(&self) -> Option<ClaimCallback> {
        None
    }
    /// Executes an unclaimed call. A nested batch can still be publishing when
    /// it reaches execution; a dispatched top-level batch is already published.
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

/// What a handler registered for one call before it was published.
///
/// Dropping it releases the registration, which is how every path between the
/// claim and dispatch ends.
pub trait ToolClaim: Send + Sync {
    /// Runs `call` as resolved and approved, keeping the registration until it
    /// settles or the cancel token fires.
    fn dispatch(
        self: Box<Self>,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'static, ToolResult>;
}
/// A tool and its handler: a host tool, or one a part registers with
/// [`ToolTable::register`].
pub struct ToolContribution {
    pub definition: ToolDefinition,
    pub handler: Arc<dyn ToolHandler>,
}

/// The callbacks the `toolRegistry` face takes for a Rust part's handler.
/// They keep the handler and its claim guards in the registering part's own
/// closures, so no object crosses the face. #2028 replaces them when the
/// branch chain adopts and runs by id.
pub struct ToolCallbacks {
    pub definition: ToolDefinition,
    pub execute: ExecuteCallback,
    pub claim: ClaimCallback,
}

pub fn tool_callbacks(tool: ToolContribution) -> ToolCallbacks {
    let definition = tool.definition.clone();
    let handler = tool.handler;
    let claims: Claims = Arc::default();
    let execute_handler = handler.clone();
    let execute_claims = claims.clone();
    let execute: ExecuteCallback = Arc::new(move |call, context| {
        let handler = execute_handler.clone();
        let claims = execute_claims.clone();
        Box::pin(async move {
            let claim = claims
                .lock()
                .unwrap()
                .remove(&(context.request_id.clone(), call.id.clone()));
            let cancel = CancellationToken::new();
            let result = match claim {
                Some(claim) => claim.dispatch(call, context, cancel).await,
                None => handler.execute_in_batch(call, context, cancel, None).await,
            };
            result.map_err(|error| ToolCallbackError {
                code: "failed".into(),
                message: error.to_string(),
            })
        })
    });
    let claim_handler = handler;
    let claim_claims = claims;
    let claim: ClaimCallback = Arc::new(move |call, context| {
        let handler = claim_handler.clone();
        let claims = claim_claims.clone();
        Box::pin(async move {
            let guard =
                handler.claim_in_batch(&call, &context, &ToolCallPublication::published_now());
            let needed = guard.is_some();
            if let Some(guard) = guard {
                claims
                    .lock()
                    .unwrap()
                    .insert((context.request_id.clone(), call.id.clone()), guard);
            }
            Ok(needed)
        })
    });
    ToolCallbacks {
        definition,
        execute,
        claim,
    }
}

/// After replacing its sets, a provider emits `ToolProviderChanged` under
/// [`tool_provider_changes`] for its Session instance, from its own context.
pub trait ToolProvider: Send + Sync + 'static {
    /// Every complete set this provider currently offers, one per key.
    fn sets(&self) -> Vec<Arc<ToolSourceSet>>;
}

/// One complete version of a source's tools. The handlers are bound to this
/// version's resources, which live as long as the set.
pub struct ToolSourceSet {
    /// `<registered name>` or `<registered name>:<instance>`.
    pub key: String,
    /// Never reused for this key, also across registry instances and
    /// processes: a version persisted in `tool_sources` names one set.
    pub version: String,
    pub tools: Vec<Arc<ToolContribution>>,
}

/// Read-only view of the source statuses for hosts; unlike `ToolTable`
/// it exposes no handler, so a Session handle may obtain it.
pub struct ToolSourcesView {
    state: watch::Receiver<ToolSourcesState>,
    generation: CancellationToken,
}

type StatusFuture = BoxFuture<'static, std::result::Result<(), HostError>>;

#[rutis::service]
impl ToolSourcesView {
    /// The status of every source key now.
    pub fn get(&self) -> ToolSourcesState {
        self.state.borrow().clone()
    }

    /// Delivers the statuses now and after each change, until the callback
    /// fails or the call is dropped. The view ends with the generation that
    /// provided it, so a reloaded registry serves its own statuses.
    pub async fn observe(
        &self,
        callback: impl Fn(ToolSourcesState) -> StatusFuture + Send + Sync + 'static,
    ) -> std::result::Result<(), HostError> {
        let cancel = CancellationToken::new();
        let _finish = cancel.clone().drop_guard();
        let mut state = self.state.clone();
        loop {
            let snapshot = state.borrow_and_update().clone();
            callback(snapshot).await?;
            tokio::select! {
                biased;
                _ = self.generation.cancelled() => return Ok(()),
                _ = cancel.cancelled() => {
                    return Err(HostError::Cancelled("tool source observation ended".into()));
                }
                changed = state.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// What the registry did with each source key, for management views.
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

/// An adoption's id: a value ToolBinding keeps, never a handler.
pub type AdoptionId = String;

/// Why a `toolRegistry` operation did not reach its reply. A tool's own
/// failure is a `ToolResult`, not one of these.
#[derive(Debug, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    Unavailable { message: String },
    #[error("{cause}")]
    Callback { cause: ToolCallbackError },
    #[error("the call was cancelled")]
    Cancelled,
    #[error("the tool registry is unloading")]
    Closed,
}

/// A contributor's own failure, carried unchanged.
#[derive(Debug, Clone, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[error("{code}: {message}")]
pub struct ToolCallbackError {
    pub code: String,
    pub message: String,
}

impl From<CallError> for ToolCallbackError {
    fn from(error: CallError) -> Self {
        match error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
        {
            Some(rutis_bridge::session::Error::Remote { name, message, .. }) => Self {
                code: name.clone(),
                message: message.clone(),
            },
            Some(other) => Self {
                code: other.code().unwrap_or("failed").into(),
                message: other.to_string(),
            },
            None => Self {
                code: "failed".into(),
                message: error.message().into(),
            },
        }
    }
}

/// One complete version a source declares: its key, a never-reused version
/// id and the declarations it offers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSet {
    pub key: String,
    pub version: String,
    pub tools: Vec<ToolDefinition>,
}

/// One call a source's execute callback runs: the set it belongs to, the
/// tool's name, and the call with its execution context.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCall {
    pub key: String,
    pub tool: String,
    pub call: ToolCall,
    pub context: ToolExecutionContext,
}

/// The generation a request prefix adopted.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
    pub adoption: AdoptionId,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Released {
    pub released: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claimed {
    pub claimed: Vec<String>,
}

/// The declarations in force and the source versions they came from, read
/// together for a context fingerprint.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Declarations {
    pub tools: Vec<ToolDefinition>,
    pub sources: Vec<ToolSourceVersion>,
}

/// What the owner did with one source key.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    pub adopted: Option<String>,
    pub rejected: Option<ToolSourceRejection>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesReply {
    pub sources: BTreeMap<String, SourceStatus>,
}

/// Whether a call may run beside the other calls of its batch, as the data
/// face names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderClass {
    Concurrent,
    Exclusive,
}

/// A registration's ordering option: an execution property of the bound
/// handler, never a declaration field.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRegistrationOptions {
    #[serde(default)]
    pub concurrency: Option<OrderClass>,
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

/// The calls a request asks the registry to claim before it publishes them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimCalls {
    pub adoption: AdoptionId,
    pub request: String,
    pub calls: Vec<ToolCall>,
    pub context: ToolExecutionContext,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseClaims {
    pub request: String,
    pub calls: Vec<ToolCall>,
}

#[derive(Default)]
struct Sources {
    current: BTreeMap<String, Arc<ToolSourceSet>>,
    /// Replaced versions, reachable while someone still holds them.
    replaced: HashMap<(String, String), Weak<ToolSourceSet>>,
    /// Every version ever held, so none is adopted twice.
    held: HashSet<(String, String)>,
}

/// The source of registered tools; its keys are `#contributed:<tool>`.
/// It starts with `#`, which no source name may contain, so it never meets a
/// source's key.
const CONTRIBUTED: &str = "#contributed";

/// The set a registered tool is offered as: one per registration, so a
/// request keeps the generation its prefix adopted. Each version is a new
/// UUID, so a restored prefix never names a later generation.
struct Offered {
    registration: Arc<Registration<Arc<ToolContribution>>>,
    set: Arc<ToolSourceSet>,
}

/// The handlers one adoption keeps alive, with the source versions it
/// declared. A request names the id, never the handlers.
struct AdoptionRecord {
    tools: HashMap<String, Arc<ToolContribution>>,
    _sets: Vec<Arc<ToolSourceSet>>,
    row: Option<String>,
}

type Claims = Arc<Mutex<HashMap<(String, String), Box<dyn ToolClaim>>>>;

struct ClaimEntry {
    row: Option<String>,
    claim: Option<Box<dyn ToolClaim>>,
}

pub struct ToolTable {
    /// Every host tool, in the host's order; a part cannot register one of
    /// these names.
    host: Vec<Arc<ToolContribution>>,
    /// `SessionConfig.tools`, the Session's mount list: the host and
    /// registered tools it declares, in this order. `None` declares every
    /// host tool and every registered tool.
    configured: Option<Vec<String>>,
    /// Names removed even when the mount list is absent or names them.
    excluded: HashSet<String>,
    tools: Arc<Registrations<Arc<ToolContribution>>>,
    providers: Arc<Registrations<Arc<dyn ToolProvider>>>,
    /// The set each registered tool is offered as.
    offered: Mutex<HashMap<String, Offered>>,
    /// Configured names nothing has registered, reported once each.
    missing: Mutex<HashSet<String>>,
    /// The operator's chosen mode; the effective one may fall back to
    /// `normal` when its entry tool is not mounted.
    mode: Mutex<ToolMode>,
    session_id: String,
    /// Serializes refreshes from read to commit, so an earlier read never
    /// overwrites a later one.
    refreshing: Mutex<()>,
    sources: Mutex<Sources>,
    state: watch::Sender<ToolSourcesState>,
    /// The generations live adoptions keep, by adoption id.
    adoptions: Arc<Mutex<HashMap<AdoptionId, AdoptionRecord>>>,
    /// The pre-publish claims a request holds, by `(request, call)`.
    claims: Arc<Mutex<HashMap<(String, String), ClaimEntry>>>,
}
/// The tool table: every host tool, registration and source version one
/// Session offers, kept for the branch chain and the data face.
impl ToolTable {
    /// Publishes `declaration` for the calling row's lifetime. `execute` runs
    /// one call; `claim` says whether the call needs a registration before it
    /// is published. The declaration must name its risk.
    pub fn register_callbacks(
        &self,
        ctx: &Ctx,
        declaration: ToolDefinition,
        execute: impl Fn(
            ToolCall,
            ToolExecutionContext,
        ) -> BoxFuture<'static, Result<ToolResult, ToolCallbackError>>
        + Send
        + Sync
        + 'static,
        claim: impl Fn(
            ToolCall,
            ToolExecutionContext,
        ) -> BoxFuture<'static, Result<bool, ToolCallbackError>>
        + Send
        + Sync
        + 'static,
        options: Option<ToolRegistrationOptions>,
    ) -> Result<(), ToolError> {
        let concurrency = match options.and_then(|options| options.concurrency) {
            Some(OrderClass::Concurrent) => ToolConcurrency::Concurrent,
            Some(OrderClass::Exclusive) | None => ToolConcurrency::Exclusive,
        };
        self.insert_tool(
            ctx,
            ToolContribution {
                definition: declaration,
                handler: Arc::new(CallbackTool {
                    execute: Arc::new(execute),
                    claim: Arc::new(claim),
                    generation: ctx.cancellation_token(),
                    concurrency,
                }),
            },
        )
        .map_err(|error| ToolError::Invalid {
            message: error.to_string(),
        })
    }

    /// The declarations in force and the source versions they came from.
    pub fn declarations(&self) -> Declarations {
        let (tools, sets) = self.snapshot();
        Declarations {
            tools,
            sources: sets
                .iter()
                .map(|set| ToolSourceVersion {
                    key: set.key.clone(),
                    version: set.version.clone(),
                })
                .collect(),
        }
    }

    /// What the owner did with each source key now.
    pub fn sources(&self) -> SourcesReply {
        SourcesReply {
            sources: self
                .state
                .borrow()
                .0
                .iter()
                .map(|(key, status)| {
                    (
                        key.clone(),
                        SourceStatus {
                            adopted: status.adopted.clone(),
                            rejected: status.rejected.clone(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// The status now and after each change, until the calling row unloads
    /// or the listener fails.
    pub async fn observe_sources(
        &self,
        ctx: &Ctx,
        listener: impl Fn(SourcesReply) -> BoxFuture<'static, Result<(), ToolListenerError>>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ToolError> {
        let mut state = self.state.subscribe();
        let cancelled = ctx.cancellation_token();
        loop {
            listener(self.sources())
                .await
                .map_err(|cause| ToolError::Callback {
                    cause: ToolCallbackError {
                        code: cause.code,
                        message: cause.message,
                    },
                })?;
            tokio::select! {
                biased;
                _ = cancelled.cancelled() => return Ok(()),
                changed = state.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// The declarations the model request carries now, projected by the mode
    /// in force.
    pub fn visible_declarations(&self) -> Vec<ToolDefinition> {
        self.visible_definitions()
    }

    /// The tool names a Code Mode program may call now; empty in the other
    /// modes.
    pub fn delegated_declarations(&self) -> Vec<ToolDefinition> {
        self.delegated_definitions()
    }

    /// The operator's chosen mode.
    pub fn mode(&self) -> ToolMode {
        self.tool_mode()
    }

    /// The mode in force: the chosen one, or `normal` when its entry tool is
    /// not mounted.
    pub fn effective_mode(&self) -> ToolMode {
        self.effective_tool_mode()
    }

    /// The mode in force from the current sets, without reading providers:
    /// for callers on the input or prompt path that must not wait on a
    /// source read.
    pub fn effective_mode_now(&self) -> ToolMode {
        self.effective_tool_mode_now()
    }

    /// Replaces the live mode. It does not re-adopt a tool set: the next
    /// request projects the same callable set under the new mode.
    pub fn set_mode(&self, mode: ToolMode) {
        self.set_tool_mode(mode)
    }

    /// Fixes the generation a request prefix runs and keeps it until
    /// `release` or the calling row unloads.
    pub fn adopt(
        &self,
        ctx: &Ctx,
        tools: Vec<ToolDefinition>,
        sources: Vec<ToolSourceVersion>,
    ) -> Result<Adoption, ToolError> {
        let mut sets = Vec::with_capacity(sources.len());
        for source in &sources {
            let set = self.source(&source.key, &source.version).ok_or_else(|| {
                ToolError::Unavailable {
                    message: format!(
                        "tool source {}@{} is no longer held",
                        source.key, source.version
                    ),
                }
            })?;
            sets.push(set);
        }
        let mut handlers = HashMap::with_capacity(tools.len());
        for definition in &tools {
            let handler = self
                .fixed(&definition.name)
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
        let row = ctx.row();
        self.adoptions.lock().unwrap().insert(
            id.clone(),
            AdoptionRecord {
                tools: handlers,
                _sets: sets,
                row: row.clone(),
            },
        );
        let adoptions = self.adoptions.clone();
        ctx.effect(move || async move {
            adoptions
                .lock()
                .unwrap()
                .retain(|_, record| record.row != row);
            Ok(())
        })
        .map_err(|error| ToolError::Invalid {
            message: error.to_string(),
        })?;
        Ok(Adoption { adoption: id })
    }

    /// Stops keeping an adoption's generation before its row unloads.
    pub fn release(&self, adoption: AdoptionId) -> Released {
        Released {
            released: self.adoptions.lock().unwrap().remove(&adoption).is_some(),
        }
    }

    /// Runs one call of an adopted generation. The contributor's failure is
    /// the `ToolResult` it returns; this reports only the registry's own.
    pub async fn run(
        &self,
        request: RunCall,
        cancelled: CancelledFn,
    ) -> Result<ToolResult, ToolError> {
        let handler = self.adopted(&request.adoption, &request.call.name)?;
        let claim = self
            .claims
            .lock()
            .unwrap()
            .remove(&(request.caller.request_id.clone(), request.call.id.clone()))
            .and_then(|entry| entry.claim);
        let cancel = CancellationToken::new();
        let _finish = cancel.clone().drop_guard();
        let context = request.caller;
        let call = request.call;
        let task_cancel = cancel.clone();
        call_until_cancelled(cancelled, cancel.clone(), async move {
            match claim {
                Some(claim) => claim.dispatch(call, context, task_cancel).await,
                None => {
                    handler
                        .handler
                        .execute_in_batch(call, context, task_cancel, None)
                        .await
                }
            }
        })
        .await
        .map_err(tool_failure)
    }

    /// Resolves a write's target without effects, before admission.
    pub async fn resolve_write(
        &self,
        request: ResolveWrite,
        cancelled: CancelledFn,
    ) -> Result<ToolCall, ToolError> {
        let handler = self.adopted(&request.adoption, &request.call.name)?;
        let cancel = CancellationToken::new();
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

    /// The class that decides whether the call shares its step.
    pub fn ordering(&self, adoption: AdoptionId, call: ToolCall) -> Result<OrderClass, ToolError> {
        let handler = self.adopted(&adoption, &call.name)?;
        Ok(match handler.handler.concurrency(&call) {
            ToolConcurrency::Concurrent => OrderClass::Concurrent,
            ToolConcurrency::Exclusive => OrderClass::Exclusive,
        })
    }

    /// Makes each call's pre-publish registration exist before
    /// `step/tool-call`, and records it with the calling row.
    pub async fn claim(&self, ctx: &Ctx, request: ClaimCalls) -> Result<Claimed, ToolError> {
        let row = ctx.row();
        let mut claimed = Vec::new();
        for call in &request.calls {
            let handler = self.adopted(&request.adoption, &call.name)?;
            let entry = match handler.handler.foreign_claim() {
                Some(claim) => {
                    let claimed = (claim.as_ref())(call.clone(), request.context.clone())
                        .await
                        .map_err(|cause| ToolError::Callback { cause })?;
                    claimed.then_some(ClaimEntry {
                        row: row.clone(),
                        claim: None,
                    })
                }
                None => handler
                    .handler
                    .claim_in_batch(call, &request.context, &ToolCallPublication::default())
                    .map(|claim| ClaimEntry {
                        row: row.clone(),
                        claim: Some(claim),
                    }),
            };
            if let Some(entry) = entry {
                self.claims
                    .lock()
                    .unwrap()
                    .insert((request.request.clone(), call.id.clone()), entry);
                claimed.push(call.id.clone());
            }
        }
        let claims = self.claims.clone();
        ctx.effect(move || async move {
            claims.lock().unwrap().retain(|_, entry| entry.row != row);
            Ok(())
        })
        .map_err(|error| ToolError::Invalid {
            message: error.to_string(),
        })?;
        Ok(Claimed { claimed })
    }

    /// Drops the claims a request never dispatched.
    pub fn release_claims(&self, request: ReleaseClaims) {
        let mut claims = self.claims.lock().unwrap();
        for call in &request.calls {
            claims.remove(&(request.request.clone(), call.id.clone()));
        }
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
}

pub struct ToolRegistry {
    table: Arc<ToolTable>,
}

/// The `toolRegistry` data face: what a part in any language registers, what
/// a branch adopts, runs and claims, and what a context fingerprint reads.
/// The table, the generations and the claims stay with [`ToolTable`]; a
/// caller holds ids and values.
#[rutis::service(name = "toolRegistry")]
impl ToolRegistry {
    pub fn register(
        &self,
        ctx: &Ctx,
        declaration: ToolDefinition,
        execute: impl Fn(
            ToolCall,
            ToolExecutionContext,
        ) -> BoxFuture<'static, Result<ToolResult, ToolCallbackError>>
        + Send
        + Sync
        + 'static,
        claim: impl Fn(
            ToolCall,
            ToolExecutionContext,
        ) -> BoxFuture<'static, Result<bool, ToolCallbackError>>
        + Send
        + Sync
        + 'static,
        options: Option<ToolRegistrationOptions>,
    ) -> Result<(), ToolError> {
        self.table
            .register_callbacks(ctx, declaration, execute, claim, options)
    }

    pub fn declarations(&self) -> Declarations {
        self.table.declarations()
    }

    pub fn sources(&self) -> SourcesReply {
        self.table.sources()
    }

    pub async fn observe_sources(
        &self,
        ctx: &Ctx,
        listener: impl Fn(SourcesReply) -> BoxFuture<'static, Result<(), ToolListenerError>>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ToolError> {
        self.table.observe_sources(ctx, listener).await
    }

    pub fn visible_declarations(&self) -> Vec<ToolDefinition> {
        self.table.visible_declarations()
    }

    pub fn delegated_declarations(&self) -> Vec<ToolDefinition> {
        self.table.delegated_declarations()
    }

    pub fn mode(&self) -> ToolMode {
        self.table.mode()
    }

    pub fn effective_mode(&self) -> ToolMode {
        self.table.effective_mode()
    }

    pub fn effective_mode_now(&self) -> ToolMode {
        self.table.effective_mode_now()
    }

    pub fn set_mode(&self, mode: ToolMode) {
        self.table.set_mode(mode)
    }

    pub fn adopt(
        &self,
        ctx: &Ctx,
        tools: Vec<ToolDefinition>,
        sources: Vec<ToolSourceVersion>,
    ) -> Result<Adoption, ToolError> {
        self.table.adopt(ctx, tools, sources)
    }

    pub fn release(&self, adoption: AdoptionId) -> Released {
        self.table.release(adoption)
    }

    pub async fn run(
        &self,
        request: RunCall,
        cancelled: CancelledFn,
    ) -> Result<ToolResult, ToolError> {
        self.table.run(request, cancelled).await
    }

    pub async fn resolve_write(
        &self,
        request: ResolveWrite,
        cancelled: CancelledFn,
    ) -> Result<ToolCall, ToolError> {
        self.table.resolve_write(request, cancelled).await
    }

    pub fn ordering(&self, adoption: AdoptionId, call: ToolCall) -> Result<OrderClass, ToolError> {
        self.table.ordering(adoption, call)
    }

    pub async fn claim(&self, ctx: &Ctx, request: ClaimCalls) -> Result<Claimed, ToolError> {
        self.table.claim(ctx, request).await
    }

    pub fn release_claims(&self, request: ReleaseClaims) {
        self.table.release_claims(request)
    }
}

fn tool_failure(error: HostError) -> ToolError {
    match error {
        HostError::Cancelled(_) => ToolError::Cancelled,
        _ => ToolError::Closed,
    }
}

impl ToolTable {
    /// Registers `tool` under its name on behalf of the part that owns
    /// `ctx`, until that part unloads. It is offered from the next read when
    /// the Session has no mount list or its list names it (#364); Permission
    /// still admits each call. The name must follow the tool name grammar,
    /// and neither a host tool nor another registration may have it.
    /// Registers `tool` under its name on behalf of the part that owns
    /// `ctx`, until that part unloads. This is the in-process path the branch
    /// chain and native parts use; other languages register through the
    /// `toolRegistry` face.
    pub fn register(&self, ctx: &Ctx, tool: ToolContribution) -> Result<(), Error> {
        self.insert_tool(ctx, tool)
    }
    fn insert_tool(&self, ctx: &Ctx, tool: ToolContribution) -> Result<(), Error> {
        let name = tool.definition.name.clone();
        if !valid_tool_name(&name) {
            return Err(invalid(format!("invalid tool name {name}")));
        }
        if self.is_host(&name) {
            return Err(invalid(format!("tool {name} is a host tool")));
        }
        self.tools.register(ctx, name, Arc::new(tool)).map(|_| ())
    }
    /// Every declaration, after taking in what is registered now (a
    /// request's read, as `snapshot`): the mounted host and registered tools
    /// (in mount list order, or the host's tools then the registered ones by
    /// name), then other source tools by key, in set order.
    fn declared(&self, sources: &Sources) -> Vec<ToolDefinition> {
        let mounted: Vec<Arc<ToolContribution>> = match &self.configured {
            Some(names) => names
                .iter()
                .filter(|name| !self.excluded.contains(*name))
                .filter_map(|name| {
                    self.fixed(name).or_else(|| {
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
            .flat_map(|set| set.tools.iter().cloned())
            .filter(|tool| !self.excluded.contains(&tool.definition.name));
        mounted
            .into_iter()
            .chain(other)
            .map(|tool| tool.definition.clone())
            .collect()
    }
    /// Whether the Session mounts `name`.
    fn mounts(&self, name: &str) -> bool {
        !self.excluded.contains(name)
            && self
                .configured
                .as_ref()
                .is_none_or(|names| names.iter().any(|mounted| mounted == name))
    }
    fn is_host(&self, name: &str) -> bool {
        self.host.iter().any(|tool| tool.definition.name == name)
    }
    /// Declarations and the source sets they were built from, read together,
    /// after taking in what is registered now.
    pub fn snapshot(&self) -> (Vec<ToolDefinition>, Vec<Arc<ToolSourceSet>>) {
        self.refresh();
        let sources = self.sources.lock().unwrap();
        let sets: Vec<_> = sources.current.values().cloned().collect();
        (self.declared(&sources), sets)
    }
    /// Every declaration, after taking in what is registered now.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.snapshot().0
    }
    /// The mounted host tool of this name.
    pub fn fixed(&self, name: &str) -> Option<Arc<ToolContribution>> {
        if !self.mounts(name) {
            return None;
        }
        self.host
            .iter()
            .find(|tool| tool.definition.name == name)
            .cloned()
    }
    /// Registers a dynamic tool source under `name` on behalf of the part
    /// that owns `ctx`, until that part unloads.
    pub fn register_source(
        &self,
        ctx: &Ctx,
        name: impl Into<String>,
        source: Arc<dyn ToolProvider>,
    ) -> Result<(), Error> {
        let name = name.into();
        if !valid_tool_name(&name) {
            return Err(invalid(format!(
                "tool source name {name} must match [A-Za-z0-9_-]{{1,64}}"
            )));
        }
        self.providers.register(ctx, name, source).map(|_| ())
    }
    /// The current version of a registered tool.
    pub fn contributed(&self, name: &str) -> Option<Arc<ToolContribution>> {
        if self.excluded.contains(name) {
            return None;
        }
        let sources = self.sources.lock().unwrap();
        let set = sources.current.get(&format!("{CONTRIBUTED}:{name}"))?;
        set.tools.first().cloned()
    }
    /// The mode in force if `mode` were chosen now.
    pub fn effective_of_mode(&self, mode: ToolMode) -> ToolMode {
        let declared = self.snapshot().0;
        match mode.entry_tool() {
            Some(entry) if declared.iter().any(|tool| tool.name == entry) => mode,
            _ => ToolMode::Normal,
        }
    }
    /// The operator's chosen mode.
    fn tool_mode(&self) -> ToolMode {
        *self.mode.lock().unwrap()
    }
    /// The mode in force: the chosen one, or `normal` when its entry tool is
    /// not mounted.
    fn effective_tool_mode(&self) -> ToolMode {
        let declared = self.snapshot().0;
        self.effective_of(&declared)
    }
    /// The effective mode from the current sets, without reading providers:
    /// for callers on the input or prompt path that must not wait on a
    /// source read.
    pub fn effective_tool_mode_now(&self) -> ToolMode {
        let sources = self.sources.lock().unwrap();
        let declared = self.declared(&sources);
        self.effective_of(&declared)
    }
    fn effective_of(&self, declared: &[ToolDefinition]) -> ToolMode {
        let mode = self.tool_mode();
        match mode.entry_tool() {
            Some(entry) if declared.iter().any(|tool| tool.name == entry) => mode,
            _ => ToolMode::Normal,
        }
    }
    /// Replaces the live mode. It does not re-adopt a tool set: the next
    /// request projects the same callable set under the new mode.
    fn set_tool_mode(&self, mode: ToolMode) {
        *self.mode.lock().unwrap() = mode;
    }
    /// The declarations the model request carries: the callable set projected
    /// by the effective mode.
    fn visible_definitions(&self) -> Vec<ToolDefinition> {
        let declared = self.snapshot().0;
        project(self.effective_of(&declared), &declared).0
    }
    /// The tool names a Code Mode program may call; empty in the other modes.
    fn delegated_definitions(&self) -> Vec<ToolDefinition> {
        let declared = self.snapshot().0;
        project(self.tool_mode(), &declared).1
    }
    /// The current or a still-held replaced version of a key.
    pub fn source(&self, key: &str, version: &str) -> Option<Arc<ToolSourceSet>> {
        let sources = self.sources.lock().unwrap();
        match sources.current.get(key) {
            Some(set) if set.version == version => Some(set.clone()),
            _ => sources
                .replaced
                .get(&(key.to_owned(), version.to_owned()))
                .and_then(Weak::upgrade),
        }
    }
    pub fn sources_state(&self) -> watch::Receiver<ToolSourcesState> {
        self.state.subscribe()
    }

    /// The registered tool sets offered now: one per mounted registration.
    /// A name the mount list gives that is neither a host tool nor
    /// registered is reported once, and offered once something registers it.
    fn contributed_sets(&self) -> Vec<Arc<ToolSourceSet>> {
        let registered: Vec<_> = self
            .tools
            .all()
            .into_iter()
            .filter(|registration| self.mounts(&registration.name))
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

    /// Applies what is registered now: each changed key is validated as a
    /// whole and replaced atomically; a missing key is withdrawn. Every
    /// source is read on any change, so a set rejected for a name another
    /// source held is retried once that name is free.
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
                        .map(|provider| (provider.name.as_str(), provider.value.sets())),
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

    /// A host tool's name and a registered tool's name are offered only by
    /// their own owner, never by another source. A name the mount list names
    /// may come from a source: the list filters host and registered tools,
    /// and each source decides its own visibility.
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

fn invalid(message: String) -> Error {
    AgentError::InvalidInput(message).into()
}

/// Whether a source key is a registered tool's. Like a host tool, it is
/// declared by a configuration without a tool part through `bind_current`.
pub fn is_contributed(key: &str) -> bool {
    owns(CONTRIBUTED, key)
}

fn owns(name: &str, key: &str) -> bool {
    key == name
        || key
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(':'))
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
        self.0.0.resolve_write(call, cancel)
    }
    fn concurrency(&self, call: &ToolCall) -> ToolConcurrency {
        self.0.0.concurrency(call)
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        self.0.0.execute(call, context, cancel)
    }
}

/// A tool of another language: `execute` is the function its row
/// registered, `claim` its pre-publish answer, and `generation` that row's
/// generation. Once the row starts unloading, a call is not made.
struct CallbackTool {
    execute: ExecuteCallback,
    claim: ClaimCallback,
    generation: CancellationToken,
    concurrency: ToolConcurrency,
}
impl ToolHandler for CallbackTool {
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        self.concurrency
    }
    fn foreign_claim(&self) -> Option<ClaimCallback> {
        Some(self.claim.clone())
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
            let result = tokio::select! {
                biased;
                _ = self.generation.cancelled() => return Err(HostError::failed("tool provider generation is unloading; this call may already have taken effect. Check the operation's state before repeating it with the current provider.")),
                _ = cancel.cancelled() => return Err(HostError::Cancelled("tool call cancelled".into())),
                result = (self.execute.as_ref())(call, context) => result,
            };
            result.map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

/// Whether `name` is declared under `mode` (§2): `normal` hides both entry
/// tools, `codemode` declares only its entry and `skill`, and `shell`
/// declares only its entry and the dialogue tools.
fn visible_under(mode: ToolMode, name: &str) -> bool {
    match mode {
        ToolMode::Normal => !matches!(name, "codemode" | "execute"),
        ToolMode::Codemode => matches!(name, "codemode" | "skill"),
        ToolMode::Shell => matches!(name, "execute" | "ask_user" | "goal_update" | "recall"),
    }
}

/// Projects `declared` under `mode`: the request's `visible` declarations and
/// the child `delegated` set. A mode whose entry tool is not in `declared`
/// runs `normal`.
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
            .filter(|tool| tool.name != "codemode")
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    (visible, delegated)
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
    registry: Key<ToolTable>,
    face: Key<ToolRegistry>,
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
            face: names.key()?,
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
                .0
                .definitions()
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
            let registry = Arc::new(ToolTable {
                host: host_tools,
                configured: config.tools.clone(),
                excluded: config.excluded_tools.iter().cloned().collect(),
                tools: Arc::default(),
                providers: Arc::default(),
                offered: Mutex::default(),
                missing: Mutex::default(),
                mode: Mutex::new(config.tool_mode),
                session_id: identity.session_id().clone(),
                refreshing: Mutex::default(),
                sources: Mutex::default(),
                state: watch::Sender::new(ToolSourcesState::default()),
                adoptions: Arc::default(),
                claims: Arc::default(),
            });
            let listener = registry.clone();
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
            let refresher = registry.clone();
            let task = tokio::spawn(async move {
                if !lifecycle.activated().await {
                    return;
                }
                loop {
                    tokio::select! {
                        biased;
                        _ = lifecycle.closing() => return,
                        _ = tools.changed() => {}
                        _ = providers.changed() => {}
                    }
                    refresher.refresh();
                }
            });
            ctx.effect(move || async move {
                task.abort();
                let _ = task.await;
                Ok(())
            })?;
            registry.refresh();
            let view = Arc::new(ToolSourcesView {
                state: registry.sources_state(),
                generation: ctx.cancellation_token(),
            });
            ctx.provide_at(self.view.clone(), view.clone())?;
            ctx.provide_at(self.registry.clone(), registry.clone())?;
            ctx.provide_at(
                self.face.clone(),
                Arc::new(ToolRegistry {
                    table: registry.clone(),
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_runtime::SessionConfig;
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

    fn registry(tools: Option<Vec<String>>, excluded_tools: Vec<String>) -> ToolTable {
        let config = Arc::new(SessionConfig {
            tools,
            excluded_tools,
            ..Default::default()
        });
        ToolTable {
            host: vec![Arc::new(ToolContribution {
                definition: definition("codemode", "code", json!({"type": "object"})),
                handler: Arc::new(Noop),
            })],
            configured: config.tools.clone(),
            excluded: config.excluded_tools.iter().cloned().collect(),
            tools: Arc::default(),
            providers: Arc::default(),
            offered: Mutex::default(),
            missing: Mutex::default(),
            mode: Mutex::new(ToolMode::Normal),
            session_id: "session".into(),
            refreshing: Mutex::default(),
            sources: Mutex::default(),
            state: watch::Sender::new(ToolSourcesState::default()),
            adoptions: Arc::default(),
            claims: Arc::default(),
        }
    }

    fn projected(mode: ToolMode, names: &[&str]) -> (Vec<String>, Vec<String>) {
        let config = Arc::new(SessionConfig {
            tools: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            ..Default::default()
        });
        let registry = ToolTable {
            host: names
                .iter()
                .map(|name| {
                    Arc::new(ToolContribution {
                        definition: definition(name, "test", json!({"type": "object"})),
                        handler: Arc::new(Noop),
                    })
                })
                .collect(),
            configured: config.tools.clone(),
            excluded: HashSet::new(),
            tools: Arc::default(),
            providers: Arc::default(),
            offered: Mutex::default(),
            missing: Mutex::default(),
            mode: Mutex::new(mode),
            session_id: "session".into(),
            refreshing: Mutex::default(),
            sources: Mutex::default(),
            state: watch::Sender::new(ToolSourcesState::default()),
            adoptions: Arc::default(),
            claims: Arc::default(),
        };
        let names = |definitions: Vec<dim_agent_types::ToolDefinition>| {
            definitions
                .into_iter()
                .map(|tool| tool.name)
                .collect::<Vec<_>>()
        };
        (
            names(registry.visible_definitions()),
            names(registry.delegated_definitions()),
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
            "codemode",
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
                vec!["skill", "codemode"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                vec![
                    "read",
                    "skill",
                    "ask_user",
                    "goal_update",
                    "recall",
                    "execute"
                ]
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
        let registry = registry(None, vec!["codemode".into()]);
        assert!(registry.declarations().tools.is_empty());
        assert!(registry.fixed("codemode").is_none());
        assert!(registry.contributed("codemode").is_none());
    }

    #[test]
    fn an_excluded_tool_is_absent_from_an_explicit_mount() {
        let registry = registry(Some(vec!["codemode".into()]), vec!["codemode".into()]);
        assert!(registry.declarations().tools.is_empty());
    }

    #[test]
    fn a_handler_that_says_nothing_is_exclusive() {
        let call = ToolCall {
            id: "call".into(),
            name: "codemode".into(),
            input: JsonObject::new(),
        };
        assert_eq!(Noop.concurrency(&call), ToolConcurrency::Exclusive);
    }

    #[test]
    fn a_registration_option_names_the_class_and_an_unknown_one_is_refused() {
        let concurrent: Option<ToolRegistrationOptions> =
            serde_json::from_value(json!({ "concurrency": "concurrent" })).unwrap();
        assert_eq!(
            concurrent.unwrap().concurrency,
            Some(OrderClass::Concurrent)
        );
        let none: Option<ToolRegistrationOptions> =
            serde_json::from_value(serde_json::Value::Null).unwrap();
        assert!(none.is_none());
        let exclusive: Option<ToolRegistrationOptions> =
            serde_json::from_value(json!({ "concurrency": "exclusive" })).unwrap();
        assert_eq!(exclusive.unwrap().concurrency, Some(OrderClass::Exclusive));
        assert!(
            serde_json::from_value::<ToolRegistrationOptions>(json!({ "concurrency": "parallel" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<ToolRegistrationOptions>(json!({ "other": true })).is_err()
        );
    }
}
