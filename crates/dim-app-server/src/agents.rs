pub(crate) mod agent_records;
pub mod compaction_settings;
pub(crate) mod external_agents;
pub(crate) mod portable;
pub(crate) mod prompt_settings;
pub(crate) mod prompt_suggestion_settings;
pub(crate) mod session_language;
pub(crate) mod session_tool_mode;
pub(crate) mod session_tree;
pub(crate) mod threads;
use crate::agents::session_tree::{default_line, ended_head};
use crate::{
    ProcessActivity, ServerConfig,
    agents::agent_records::AgentDeleteOutcome,
    environment::worktrees::{
        CreateError as WorktreeCreateError, CreatedWorktreeReply, ManagedWorktrees, WorktreeError,
    },
    protocol::{AgentDetail, AgentInfo, CreateWorktree, SessionAttention, SessionOrigin},
    settings::Settings,
    storage::{LaunchKeyInput, LaunchKeyLookup, LaunchKeyRecord, PreparedWorktree, SessionStore},
};
use dim_agent_capabilities::{
    host_config::{InheritanceSeed, SessionInstructionInheritance},
    methods::RpcError,
    model_provider::service::ProviderService,
    permission::approval::Approval,
    prompt::sources::{self as prompt_sources, PromptSources},
};
use dim_agent_runtime::{
    AGENT_GROUP, Agent, AgentBuilder, AgentError, CollaborationRole, CreateSessionOptions, InUse,
    Modules, Names, NoConfig, QueryFilter, QueryOperand, QueryOutput, QueryPage, QueryPick,
    QueryRow, QuerySelect, QuerySpec, QueryValue, RestoreSessionOptions, RouteError, Session,
    SessionConfig, TimelineKey, TimelineQuery, TimelineQueryScope, TimelineReadScope,
    TimelineReadSegment,
};
pub use dim_agent_types::AgentProfile;
use dim_agent_types::{ROOT_BRANCH_ID, TimelinePosition};
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState, FiberView, Key, TypeKey,
};
use rutis::{Ctx, Event, Plugin};
use rutis_loader::Loader;
use rutis_loader::edit::{Instance, InstanceResult};
use rutis_loader::resolve::Build;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

mod attention;
mod configuration;
pub(crate) use configuration::{PreviewModel, check_configuration, configured_selection};
mod fork;
pub(crate) use fork::{
    cut_before_attachment_companion, in_field, interrupted_at, read_one, running_background_filter,
    unconsumed_input_filter,
};
mod launch;
pub(crate) use launch::{LaunchClaim, LaunchStart, validate_launch_id};
pub(crate) const SESSION_NAMESPACE: &str = "session.agent";

mod sessions;
#[cfg(feature = "testing")]
pub use sessions::SessionsTestBackend;
#[cfg(feature = "testing")]
pub use sessions::sessions_from_test_backend;
pub use sessions::{
    CallRequest, DefaultBranchReply, ExistsReply, HistoryPage, HistoryRequest, LaunchModelRequest,
    LaunchOrigin, LaunchReply, LaunchRequest, SessionPermissions, SessionRef, SessionRequest,
    Sessions, SessionsError, SessionsErrorKind,
};

struct SessionCleanup {
    index: Arc<AgentIndex>,
    session_id: String,
    armed: bool,
}

impl SessionCleanup {
    fn armed(index: &Arc<AgentIndex>, session_id: &str) -> Self {
        Self {
            index: index.clone(),
            session_id: session_id.to_owned(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let index = self.index.clone();
        let session_id = self.session_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = index.rollback(&session_id).await;
            });
        }
    }
}

pub(crate) struct StartedSession {
    session: Session,
    cleanup: SessionCleanup,
    held: SessionUse,
}

impl StartedSession {
    fn session(&self) -> &Session {
        &self.session
    }

    fn into_session(mut self) -> (Session, SessionUse) {
        self.cleanup.disarm();
        (self.session, self.held)
    }

    async fn discard(self) {
        self.cleanup.discard().await;
    }
}

pub(crate) enum PendingSession {
    Session(StartedSession),
    Worktree(Box<crate::environment::worktrees::Creation<StartedSession>>),
}

impl PendingSession {
    pub(crate) fn session(&self) -> &Session {
        match self {
            Self::Session(started) => started.session(),
            Self::Worktree(creation) => creation.value().session(),
        }
    }

    pub(crate) fn adopt(self) -> (Session, SessionUse, Option<CreatedWorktreeReply>) {
        match self {
            Self::Session(started) => {
                let (session, held) = started.into_session();
                (session, held, None)
            }
            Self::Worktree(creation) => {
                let (created, started) = (*creation).adopt();
                let (session, held) = started.into_session();
                (session, held, Some(created.reply()))
            }
        }
    }

    pub(crate) async fn discard(self) {
        match self {
            Self::Session(started) => started.discard().await,
            Self::Worktree(creation) => (*creation).discard().await,
        }
    }
}

impl SessionCleanup {
    fn discard(mut self) -> BoxFuture<'static, ()> {
        self.armed = false;
        let index = self.index.clone();
        let session_id = self.session_id.clone();
        Box::pin(async move {
            if let Err(error) = index.rollback(&session_id).await {
                tracing::warn!(
                    %session_id,
                    %error,
                    "an abandoned creation could not roll back its Session"
                );
            }
        })
    }
}

impl crate::environment::worktrees::CreationOutcome for StartedSession {
    fn discard(self) -> BoxFuture<'static, ()> {
        self.cleanup.discard()
    }
}

pub(crate) enum CreateSessionError {
    Agent(AgentError),
    Worktree(WorktreeError),
    Rpc(RpcError),
}
impl From<CreateSessionError> for RpcError {
    fn from(error: CreateSessionError) -> Self {
        match error {
            CreateSessionError::Agent(error) => error.into(),
            CreateSessionError::Worktree(error) => error.rpc(),
            CreateSessionError::Rpc(error) => error,
        }
    }
}

const INITIAL_TITLE: &str = "initialTitle";

const ATTENTION_CHANGE_CAPACITY: usize = 128;

fn process_default(defaults: &SessionConfig) -> AgentProfile {
    AgentProfile {
        name: "default".into(),
        description: String::new(),
        system_prompt: defaults.system_prompt.clone(),
        tools: defaults.tools.clone(),
        skills: None,
        model: None,
    }
}
pub(crate) fn local_project_cwd(config: &SessionConfig) -> Option<String> {
    match &config.environments {
        Some(environments) => environments
            .envs
            .get("local")
            .map(|entry| entry.cwd.clone()),
        None => Some(config.cwd.clone()),
    }
}

fn effective_attach_cwd<'a>(
    config: &'a SessionConfig,
    inherited: Option<&'a Result<crate::environment::session::InheritedEnvironments, String>>,
) -> Result<&'a str, &'a str> {
    match inherited {
        Some(Ok(inherited)) => Ok(inherited.cwd()),
        Some(Err(message)) => Err(message.as_str()),
        None => Ok(config.cwd.as_str()),
    }
}

async fn check_expected_cwd(
    effective_cwd: Result<&str, &str>,
    expected: &Path,
) -> dim_agent_runtime::Result<()> {
    let cwd = effective_cwd.map_err(|message| AgentError::InvalidInput(message.to_owned()))?;
    if Path::new(cwd) != expected
        && !tokio::fs::canonicalize(cwd)
            .await
            .is_ok_and(|actual| actual == expected)
    {
        return Err(AgentError::InvalidInput(
            "Session cwd does not match expectedCwd".into(),
        ));
    }
    Ok(())
}

pub(crate) fn session_config(profile: &AgentProfile, defaults: &SessionConfig) -> SessionConfig {
    let mut config = defaults.clone();
    config.system_prompt = profile.system_prompt.clone();
    config.tools = profile.tools.clone();
    if let Some(skills) = &profile.skills {
        config.skills = Some(skills.clone());
    }
    if let Some(model) = &profile.model {
        config.model = dim_agent_types::ModelSelection {
            provider_id: model.provider_id.clone(),
            model_id: model.model_id.clone(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        };
    }
    config
}

pub(crate) fn validate_skill_names(skills: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for name in skills {
        if name.trim().is_empty() {
            return Err("Skill names must not be empty".into());
        }
        if !seen.insert(name) {
            return Err(format!("Skill {name} is listed twice"));
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct ExternalHost {
    pub driver: dim_agent_capabilities::agent_loop::external_agent::DescribeReply,
    pub generation: u64,
}

#[derive(Clone)]
pub enum HostExecution {
    Native,
    External(ExternalHost),
}

pub struct AgentHost {
    pub agent: Agent,
    pub agent_id: String,
    pub default: bool,
    profile: Arc<std::sync::RwLock<AgentProfile>>,
    pub owner: Option<String>,
    pub execution: HostExecution,
    pub(crate) ctx: Ctx,
}

impl AgentHost {
    pub fn external(&self) -> Option<&ExternalHost> {
        match &self.execution {
            HostExecution::Native => None,
            HostExecution::External(external) => Some(external),
        }
    }

    pub fn driver(
        &self,
    ) -> Option<&dim_agent_capabilities::agent_loop::external_agent::DescribeReply> {
        self.external().map(|external| &external.driver)
    }

    pub fn driver_generation(&self) -> Option<u64> {
        self.external().map(|external| external.generation)
    }

    pub fn is_external(&self) -> bool {
        matches!(self.execution, HostExecution::External(_))
    }

    pub(crate) fn native_provider(
        &self,
        ctx: &Ctx,
    ) -> Option<Arc<crate::provider::ProviderService>> {
        (!self.is_external())
            .then(|| ctx.get::<crate::provider::ProviderService>())
            .flatten()
    }

    pub fn profile(&self) -> AgentProfile {
        self.profile.read().expect("agent profile").clone()
    }

    pub(crate) fn set_profile(&self, profile: AgentProfile) {
        *self.profile.write().expect("agent profile") = profile;
    }

    pub(crate) fn info(&self) -> AgentInfo {
        let profile = self.profile();
        AgentInfo {
            agent_id: self.agent_id.clone(),
            default: self.default,
            name: profile.name,
            description: profile.description,
            sessions: self.agent.sessions().len(),
            driver: self.driver().cloned(),
        }
    }

    pub(crate) fn detail(&self) -> AgentDetail {
        let profile = self.profile();
        AgentDetail {
            agent_id: self.agent_id.clone(),
            default: self.default,
            name: profile.name.clone(),
            description: profile.description.clone(),
            sessions: self.agent.sessions().len(),
            driver: self.driver().cloned(),
            profile,
        }
    }
}

#[derive(Debug)]
pub(crate) enum AcquireSessionError {
    ExternalDriverUnavailable {
        session_id: String,
        agent_id: String,
        driver_id: String,
    },
    Runtime(AgentError),
}

impl From<AgentError> for AcquireSessionError {
    fn from(error: AgentError) -> Self {
        Self::Runtime(error)
    }
}

impl AcquireSessionError {
    pub(crate) fn into_rpc_error(self) -> RpcError {
        match self {
            Self::ExternalDriverUnavailable { driver_id, .. } => {
                let mut error = RpcError::app(
                    -32000,
                    "external_driver_unavailable",
                    format!("External agent driver `{driver_id}` is unavailable"),
                );
                if let Some(data) = error.data.as_mut() {
                    data.details
                        .insert("driverId".into(), serde_json::Value::String(driver_id));
                }
                error
            }
            Self::Runtime(error) => RpcError::from(error),
        }
    }

    pub(crate) fn into_read_rpc_error(self) -> RpcError {
        match self {
            Self::ExternalDriverUnavailable { .. } => self.into_rpc_error(),
            Self::Runtime(error) => RpcError::from_session_read(error),
        }
    }

    pub(crate) fn into_agent_error(self) -> AgentError {
        match self {
            Self::ExternalDriverUnavailable {
                session_id,
                agent_id,
                ..
            } => AgentError::Storage(format!(
                "Session {session_id} owner {agent_id} is unavailable"
            )),
            Self::Runtime(error) => error,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SessionRestored {
    pub agent_id: String,
    pub session_id: String,
}
impl Event for SessionRestored {
    const NAME: &'static str = "agent/session-restored";
    type Value = ();
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct UnloadedSessionDeleted {
    pub agent_id: String,
    pub session_id: String,
}
impl Event for UnloadedSessionDeleted {
    const NAME: &'static str = "agent/unloaded-session-deleted";
    type Value = ();
}
pub use dim_agent_capabilities::SessionDeleted;

#[derive(Debug, thiserror::Error)]
pub enum AgentOpError {
    #[error("unknown agent: {0}")]
    Unknown(String),
    #[error("the default agent cannot be modified or deleted")]
    Default,
    #[error("external driver agents are managed by their plugin")]
    DriverManaged,
    #[error("agent is still referenced by one or more sessions: {0}")]
    InUse(String),
    #[error("invalid agent profile: {0}")]
    InvalidProfile(String),
    #[error("agent initialization failed: {0}")]
    Build(#[from] AgentError),
    #[error("agent settlement failed: {0}")]
    Settle(AgentError),
    #[error("agent unload failed: {0}")]
    Unload(Arc<ErrorKind>),
}
impl From<AgentOpError> for RpcError {
    fn from(error: AgentOpError) -> Self {
        match error {
            AgentOpError::Unknown(_) => crate::protocol::agent_unknown(),
            AgentOpError::Default => Self::app(
                -32000,
                "agent_default",
                "The default Agent cannot be modified or deleted",
            ),
            AgentOpError::DriverManaged => Self::app(
                -32000,
                "agent_driver_managed",
                "External driver agents are managed by their plugin",
            ),
            AgentOpError::InUse(_) => Self::app(
                -32000,
                "agent_in_use",
                "Agent is still referenced by one or more sessions",
            ),
            AgentOpError::InvalidProfile(message) => Self::invalid(message),
            AgentOpError::Build(_) => {
                Self::app(-32000, "agent_build_failed", "Agent initialization failed")
            }
            AgentOpError::Unload(_) => Self::wire(-32000, "Agent unload failed"),
            AgentOpError::Settle(_) => Self::wire(-32000, "Agent settlement failed"),
        }
    }
}

type DirectoryRequest = (Vec<PathBuf>, CancellationToken);

#[derive(Default)]
struct InitialDirectories {
    roots: Vec<(PathBuf, PathBuf)>,
    awaiting_attach: Option<CancellationToken>,
}

#[derive(Default)]
struct SessionSlot {
    awaiting_attach: Mutex<Option<CancellationToken>>,
    additional_directories: Arc<crate::permissions::session_grants::AdditionalDirectories>,
    gate: Arc<tokio::sync::Mutex<()>>,
    model_updates: Arc<tokio::sync::Mutex<()>>,
    uses: AtomicUsize,
    acquired: AtomicU64,
    closing: AtomicBool,
    closed: AtomicBool,
    deleted: AtomicBool,
}
pub(crate) struct SummaryCutoff {
    pub(crate) preview_through: u64,
    pub(crate) activity_through: u64,
    pub(crate) default: String,
}

pub(crate) struct SessionPosition {
    pub(crate) sequence: u64,
    pub(crate) default_branch: crate::protocol::BranchCursor,
    pub(crate) running: bool,
    pub(crate) turn_id: Option<String>,
}

pub(crate) struct SessionUse {
    pub host: Arc<AgentHost>,
    pub session: Session,
    pub(crate) effective_cwd: String,
    slot: Arc<SessionSlot>,
    _activity: Arc<tokio_util::sync::DropGuard>,
}
impl SessionUse {
    pub(crate) fn attached(&self) {
        self.slot.awaiting_attach.lock().unwrap().take();
    }

    pub(crate) async fn admission(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.slot.gate.clone().lock_owned().await
    }

    pub(crate) fn is_exclusive(&self, attached: bool) -> bool {
        self.slot.uses.load(Ordering::Acquire) == 1 + usize::from(attached)
    }
}
impl Clone for SessionUse {
    fn clone(&self) -> Self {
        self.slot.uses.fetch_add(1, Ordering::AcqRel);
        Self {
            host: self.host.clone(),
            session: self.session.clone(),
            effective_cwd: self.effective_cwd.clone(),
            slot: self.slot.clone(),
            _activity: self._activity.clone(),
        }
    }
}
impl Drop for SessionUse {
    fn drop(&mut self) {
        self.slot.uses.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) enum ThreadTargetLifecycle {
    Live(Session),
    Unloaded,
    Closed,
    Deleted,
}

pub(crate) struct SessionRead {
    _gate: tokio::sync::OwnedMutexGuard<()>,
    target: ThreadTargetGuard,
    pub session: Option<Session>,
}

impl SessionRead {
    pub async fn history_path(&self) -> dim_agent_runtime::Result<crate::protocol::HistoryPath> {
        let index = &self.target.index;
        let id = &self.target.id;
        let stored;
        let (config, path) = if let Some(session) = &self.session {
            let directory = session_tree::directory(session)?;
            let default = &directory.default;
            let head = directory
                .lines
                .iter()
                .find(|line| &line.info.id == default)
                .ok_or_else(|| AgentError::UnknownBranch(default.clone()))?
                .head;
            (
                session.config(),
                fork::branch_chain(&directory, default, head)?,
            )
        } else {
            let store = index
                .session_store()
                .ok_or_else(|| AgentError::Closed(id.clone()))?;
            stored = store
                .session_config(id)
                .await?
                .ok_or_else(|| AgentError::Closed(id.clone()))?;
            let path = dim_agent_capabilities::timeline_tree::read::stored_default_chain(
                store.timeline_store().as_ref(),
                id,
            )
            .await?;
            (&stored, path)
        };
        let member = index.member_environment(id, config).await?;
        let inherited = member
            .as_ref()
            .map(|member| crate::environment::session::inherited_from_state(config, &member.state));
        Ok(crate::protocol::HistoryPath {
            cwd: effective_attach_cwd(config, inherited.as_ref())
                .unwrap_or(&config.cwd)
                .to_owned(),
            default_branch_id: path
                .last()
                .ok_or_else(|| AgentError::Closed(id.clone()))?
                .0
                .clone(),
            chain: path
                .into_iter()
                .map(|(branch_id, through)| crate::protocol::HistorySegment { branch_id, through })
                .collect(),
        })
    }
}

pub(crate) struct ThreadTargetGuard {
    index: Arc<AgentIndex>,
    id: String,
    slot: Option<Arc<SessionSlot>>,
}

impl ThreadTargetGuard {
    pub(crate) fn lifecycle(&self) -> ThreadTargetLifecycle {
        let slot = self.slot.as_ref().expect("thread target guard active");
        if slot.deleted.load(Ordering::Acquire) {
            return ThreadTargetLifecycle::Deleted;
        }
        if slot.closed.load(Ordering::Acquire) || slot.closing.load(Ordering::Acquire) {
            return ThreadTargetLifecycle::Closed;
        }
        let inner = self.index.directory.inner.lock().expect("agent index");
        for entry in inner.agents.values() {
            if let Some(session) = entry.host.agent.get_session(&self.id)
                && !session.is_unloading()
            {
                return ThreadTargetLifecycle::Live(session);
            }
        }
        ThreadTargetLifecycle::Unloaded
    }
}

impl Drop for ThreadTargetGuard {
    fn drop(&mut self) {
        drop(self.slot.take());
        self.index
            .directory
            .inner
            .lock()
            .expect("agent index")
            .sweep();
    }
}

pub(crate) enum DeleteOutcome {
    Removed(bool),
    InUse(String),
}

pub(crate) enum ArchiveOutcome {
    Archived { archived_at: u64, changed: bool },
    InUse(String),
    LoopReadFailed(&'static str),
    NotFound,
    MemberRefused,
}

pub(crate) enum UnarchiveOutcome {
    Unarchived { changed: bool },
    NotFound,
    MemberRefused,
}

struct Removed {
    deleted: bool,
    notices: Vec<DeletedNotice>,
}

enum DeletedNotice {
    Unloaded(UnloadedSessionDeleted),
    Session(SessionDeleted),
}

struct Entry {
    host: Arc<AgentHost>,
    view: FiberView,
}
struct Owner {
    agent: String,
    cwd: String,
    load: u64,
}
#[derive(Default)]
struct ExternalGenerationWatermarks {
    highest_published: u64,
    highest_retired: u64,
}
#[derive(Default)]
struct Inner {
    agents: BTreeMap<String, Entry>,
    sessions: HashMap<String, Arc<SessionSlot>>,
    unavailable_agents: HashMap<String, String>,
    unavailable_sessions: HashMap<String, String>,
    pending: HashMap<(String, Option<u64>), Arc<AgentHost>>,
    closing: HashMap<(String, Option<u64>), Arc<AgentHost>>,
    versions: HashMap<String, (String, u32)>,
    archived: HashMap<String, u64>,
    owners: HashMap<String, Owner>,
    loads: u64,
    instances: HashMap<(String, Option<u64>), FiberView>,
    external_generations: HashMap<String, ExternalGenerationWatermarks>,
    external_starting: HashSet<(String, u64)>,
}

impl Inner {
    fn can_publish_external(&self, agent_id: &str, generation: u64) -> bool {
        if let Some(marks) = self.external_generations.get(agent_id)
            && (generation <= marks.highest_published || generation <= marks.highest_retired)
        {
            return false;
        }
        !self
            .agents
            .get(agent_id)
            .and_then(|entry| entry.host.driver_generation())
            .is_some_and(|existing| generation <= existing)
    }
    fn is_external_retired(&self, agent_id: &str, generation: u64) -> bool {
        self.external_generations
            .get(agent_id)
            .is_some_and(|marks| generation <= marks.highest_retired)
    }
    fn mark_external_published(&mut self, agent_id: &str, generation: u64) {
        self.external_starting
            .remove(&(agent_id.to_owned(), generation));
        let marks = self
            .external_generations
            .entry(agent_id.to_owned())
            .or_default();
        marks.highest_published = marks.highest_published.max(generation);
    }
    fn mark_external_retired(&mut self, agent_id: &str, generation: u64) {
        self.external_starting
            .remove(&(agent_id.to_owned(), generation));
        let marks = self
            .external_generations
            .entry(agent_id.to_owned())
            .or_default();
        marks.highest_retired = marks.highest_retired.max(generation);
    }
    fn is_external_transitioning(&self, agent_id: &str) -> bool {
        self.external_starting.iter().any(|(id, _)| id == agent_id)
            || self.pending.keys().any(|(id, _)| id == agent_id)
            || self.closing.keys().any(|(id, _)| id == agent_id)
    }
    fn closed(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|slot| slot.closed.load(Ordering::Acquire))
    }
    fn uses(&self, id: &str) -> usize {
        self.sessions
            .get(id)
            .map_or(0, |slot| slot.uses.load(Ordering::Acquire))
    }
    fn settle(&mut self, id: &str, load: Option<u64>) -> Option<String> {
        let owner = self.owners.get(id)?;
        if load.is_some_and(|load| owner.load != load) {
            return None;
        }
        self.owners.remove(id).map(|owner| owner.cwd)
    }
    fn own(&mut self, id: &str, agent: &str, cwd: &str) -> u64 {
        self.loads += 1;
        self.owners.insert(
            id.to_owned(),
            Owner {
                agent: agent.to_owned(),
                cwd: cwd.to_owned(),
                load: self.loads,
            },
        );
        self.loads
    }
    fn owns(&self, cwd: &str) -> bool {
        self.owners.values().any(|owner| owner.cwd == cwd)
    }
    fn owner(&self, id: &str) -> Option<Arc<AgentHost>> {
        if let Some((agent, _)) = self.versions.get(id) {
            if let Some(entry) = self.agents.get(agent)
                && entry.host.agent.get_session(id).is_some()
            {
                return Some(entry.host.clone());
            }
            if let Some(host) = self.closing.values().find(|host| {
                host.agent_id == *agent
                    && !host.is_external()
                    && host.agent.get_session(id).is_some()
            }) {
                return Some(host.clone());
            }
            if let Some(entry) = self.agents.get(agent) {
                return Some(entry.host.clone());
            }
            if let Some(host) = self
                .closing
                .values()
                .find(|host| host.agent_id == *agent && !host.is_external())
            {
                return Some(host.clone());
            }
        }
        self.agents
            .values()
            .find(|entry| entry.host.agent.get_session(id).is_some())
            .map(|entry| entry.host.clone())
    }
    fn sweep(&mut self) {
        let Inner {
            sessions,
            agents,
            closing,
            ..
        } = self;
        sessions.retain(|id, slot| {
            Arc::strong_count(slot) > 1
                || (slot.closed.load(Ordering::Acquire) && !slot.deleted.load(Ordering::Acquire))
                || agents
                    .values()
                    .map(|entry| &entry.host)
                    .chain(closing.values())
                    .any(|host| host.agent.get_session(id).is_some())
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MemberLineage {
    NonMember,
    LocalParent(String),
    RemoteHosted,
}

pub(crate) struct MemberEnvironment {
    pub leader: String,
    pub state: Arc<Mutex<dim_agent_capabilities::environment::SessionEnvState>>,
}

pub(crate) struct AgentDirectory {
    pub(crate) attention_changes: tokio::sync::broadcast::Sender<String>,
    family_environments: Arc<dim_agent_capabilities::environment::SessionEnvironmentResolver>,
    session_instructions: Arc<SessionInstructionInheritance>,
    lineage: Mutex<HashMap<String, MemberLineage>>,
    inner: Mutex<Inner>,
    settings: Mutex<Weak<Settings>>,
    finished: AtomicBool,
    persisted: AtomicBool,
    draining: AtomicBool,
    pub(crate) paused: Mutex<Vec<dim_agent_runtime::SessionPause>>,
    ctx: Ctx,
    default_agent_id: OnceLock<String>,
    server_instance_id: String,
}
struct MemberRegistrationGuard {
    directory: Arc<AgentDirectory>,
    member: String,
    state: Option<Arc<Mutex<dim_agent_capabilities::environment::SessionEnvState>>>,
    committed: bool,
}

impl Drop for MemberRegistrationGuard {
    fn drop(&mut self) {
        drop(self.state.take());
        if !self.committed {
            self.directory.forget_member(&self.member);
        } else {
            self.directory.family_environments.prune();
        }
    }
}

async fn run_session_creation(
    host: Arc<AgentHost>,
    config: SessionConfig,
    options: CreateSessionOptions,
    mut guard: Option<MemberRegistrationGuard>,
) -> dim_agent_runtime::Result<Session> {
    tokio::spawn(async move {
        let result = host.agent.create_session(config, options).await;
        if result.is_ok()
            && let Some(guard) = &mut guard
        {
            guard.committed = true;
        }
        result
    })
    .await
    .map_err(|error| AgentError::fault("Session creation", error.to_string()))?
}

impl AgentDirectory {
    fn register_member_for_creation(
        self: &Arc<Self>,
        id: &str,
        role: CollaborationRole,
        member: Option<&MemberEnvironment>,
    ) -> Option<MemberRegistrationGuard> {
        let state = if let Some(member) = member {
            self.record_local_parent(id, &member.leader);
            Some(
                self.family_environments
                    .get_or_insert_state(&member.leader, || member.state.clone()),
            )
        } else if role == CollaborationRole::Member {
            self.record_remote_hosted(id);
            None
        } else {
            return None;
        };
        Some(MemberRegistrationGuard {
            directory: self.clone(),
            member: id.to_owned(),
            state,
            committed: false,
        })
    }

    pub(crate) fn record_remote_hosted(&self, member: &str) {
        self.lineage
            .lock()
            .expect("member lineage")
            .insert(member.to_owned(), MemberLineage::RemoteHosted);
    }

    pub(crate) fn record_local_parent(&self, member: &str, leader: &str) {
        self.lineage.lock().expect("member lineage").insert(
            member.to_owned(),
            MemberLineage::LocalParent(leader.to_owned()),
        );
        self.family_environments.link(member, leader);
    }

    pub(crate) fn lineage(&self, member: &str) -> MemberLineage {
        self.lineage
            .lock()
            .expect("member lineage")
            .get(member)
            .cloned()
            .unwrap_or(MemberLineage::NonMember)
    }

    pub(crate) fn forget_member(&self, member: &str) {
        self.lineage.lock().expect("member lineage").remove(member);
        self.family_environments.unlink(member);
        self.session_instructions.forget(member);
        self.family_environments.prune();
    }

    fn members_of(&self, leader: &str) -> Vec<String> {
        self.lineage
            .lock()
            .expect("member lineage")
            .iter()
            .filter(|(_, lineage)| {
                matches!(lineage, MemberLineage::LocalParent(candidate) if candidate == leader)
            })
            .map(|(member, _)| member.clone())
            .collect()
    }

    pub(crate) fn loaded_members_of(&self, leader: &str) -> Vec<dim_agent_runtime::RoutedSession> {
        let ids = self.members_of(leader);
        if ids.is_empty() {
            return Vec::new();
        }
        let hosts: Vec<_> = {
            let inner = self.inner.lock().expect("agent index");
            inner
                .agents
                .values()
                .filter(|entry| !entry.host.is_external())
                .map(|entry| entry.host.clone())
                .collect()
        };
        ids.into_iter()
            .filter_map(|id| hosts.iter().find_map(|h| h.agent.routed_session(&id)))
            .filter(|r| !r.session().is_closing() && !r.session().is_unloading())
            .collect()
    }

    fn slot(&self, id: &str) -> Arc<SessionSlot> {
        let mut index = self.inner.lock().expect("agent index");
        index.sessions.entry(id.to_owned()).or_default().clone()
    }

    pub(crate) fn additional_directories(
        &self,
        id: &str,
    ) -> Arc<crate::permissions::session_grants::AdditionalDirectories> {
        self.slot(id).additional_directories.clone()
    }

    pub(crate) fn active_session_workspace_roots(&self) -> Vec<PathBuf> {
        let (hosts, pending_owners, mut roots) = {
            let inner = self.inner.lock().expect("agent index");
            let hosts: Vec<Arc<AgentHost>> = inner
                .agents
                .values()
                .map(|entry| entry.host.clone())
                .chain(inner.closing.values().cloned())
                .collect();
            let owners: Vec<(String, String)> = inner
                .owners
                .iter()
                .map(|(session_id, owner)| (session_id.clone(), owner.cwd.clone()))
                .collect();
            let mut roots = Vec::new();
            for slot in inner.sessions.values() {
                let entries = slot.additional_directories.roots.lock().unwrap();
                roots.extend(entries.iter().map(|(_, root)| root.clone()));
            }
            (hosts, owners, roots)
        };
        let mut seen_sessions = HashSet::new();
        for host in hosts {
            for session in host.agent.sessions() {
                if session.is_closing() || session.is_unloading() {
                    continue;
                }
                seen_sessions.insert(session.id().to_owned());
                let cwd = match session
                    .session_service::<dim_agent_capabilities::environment::SessionEnvironments>()
                {
                    Ok(envs) => envs
                        .get()
                        .envs
                        .get(dim_agent_capabilities::environment::LOCAL_TARGET)
                        .map(|entry| entry.cwd.clone()),
                    Err(_) => local_project_cwd(session.config()),
                };
                if let Some(cwd) = cwd {
                    roots.push(PathBuf::from(cwd));
                }
            }
        }
        for (session_id, cwd) in pending_owners {
            if !seen_sessions.contains(&session_id) {
                roots.push(PathBuf::from(cwd));
            }
        }
        roots
    }

    pub(crate) fn routed_session(&self, id: &str) -> Option<dim_agent_runtime::RoutedSession> {
        let inner = self.inner.lock().expect("agent index");
        inner
            .agents
            .values()
            .find_map(|entry| entry.host.agent.get_session(id).map(|_| entry.host.clone()))
            .and_then(|host| host.agent.routed_session(id))
    }
    fn register(&self, host: Arc<AgentHost>) {
        let mut inner = self.inner.lock().expect("agent index");
        let generation = host.driver_generation();
        let key = (host.agent_id.clone(), generation);
        match inner.instances.get(&key).cloned() {
            Some(view) if !inner.pending.contains_key(&key) => {
                let same_slot = match generation {
                    Some(generation) => {
                        !inner.is_external_retired(&host.agent_id, generation)
                            && inner.agents.get(&host.agent_id).is_some_and(|entry| {
                                entry.host.driver_generation() == Some(generation)
                            })
                    }
                    None => inner
                        .agents
                        .get(&host.agent_id)
                        .is_none_or(|entry| entry.host.driver_generation().is_none()),
                };
                if same_slot {
                    inner
                        .agents
                        .insert(host.agent_id.clone(), Entry { host, view });
                }
            }
            _ => {
                inner.pending.insert(key, host);
            }
        }
    }
    fn forget_key(&self, agent_id: &str, generation: Option<u64>) {
        let mut inner = self.inner.lock().expect("agent index");
        let removed_active = inner
            .agents
            .get(agent_id)
            .is_some_and(|entry| entry.host.driver_generation() == generation);
        if removed_active {
            inner.agents.remove(agent_id);
        }
        inner.pending.remove(&(agent_id.to_owned(), generation));
        let keep_persisted_external = self.persisted.load(Ordering::Acquire)
            && crate::agents::external_agents::is_external_agent_id(agent_id);
        if !keep_persisted_external && !inner.agents.contains_key(agent_id) {
            inner.versions.retain(|_, (owner, _)| owner != agent_id);
        }
    }
    fn forget_host(&self, host: &Arc<AgentHost>, own_sessions: &HashSet<String>) {
        let mut inner = self.inner.lock().expect("agent index");
        if inner
            .agents
            .get(&host.agent_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.host, host))
        {
            inner.agents.remove(&host.agent_id);
        }
        let key = (host.agent_id.clone(), host.driver_generation());
        if inner
            .pending
            .get(&key)
            .is_some_and(|pending| Arc::ptr_eq(pending, host))
        {
            inner.pending.remove(&key);
        }
        let keep_persisted_external = self.persisted.load(Ordering::Acquire) && host.is_external();
        if !keep_persisted_external {
            if inner.agents.contains_key(&host.agent_id) {
                inner
                    .versions
                    .retain(|session_id, _| !own_sessions.contains(session_id));
            } else {
                inner
                    .versions
                    .retain(|_, (owner, _)| owner != &host.agent_id);
            }
        }
    }
    fn own(self: &Arc<Self>, id: &str, agent: &str, cwd: &str) -> ProjectOwnership {
        let load = self.inner.lock().expect("agent index").own(id, agent, cwd);
        ProjectOwnership {
            directory: self.clone(),
            session: id.to_owned(),
            load,
        }
    }
    fn settle(&self, id: &str, load: Option<u64>) {
        let cwd = {
            let mut inner = self.inner.lock().expect("agent index");
            let Some(cwd) = inner.settle(id, load) else {
                return;
            };
            if inner.owns(&cwd) {
                return;
            }
            cwd
        };
        let settings = self.settings.lock().unwrap().upgrade();
        if let Some(settings) = settings {
            crate::settings::release_project(&settings, Path::new(&cwd));
        }
    }
    #[cfg(test)]
    fn settle_agent(&self, agent: &str) {
        self.settle_agent_sessions(agent, None);
    }
    fn settle_agent_sessions(&self, agent: &str, own_sessions: Option<&HashSet<String>>) {
        let released = {
            let mut inner = self.inner.lock().expect("agent index");
            let scoped = own_sessions.filter(|_| inner.agents.contains_key(agent));
            let removed: Vec<String> = inner
                .owners
                .iter()
                .filter(|(session_id, owner)| {
                    owner.agent == agent
                        && scoped.is_none_or(|sessions| sessions.contains(*session_id))
                })
                .map(|(_, owner)| owner.cwd.clone())
                .collect();
            inner.owners.retain(|session_id, owner| {
                owner.agent != agent
                    || scoped.is_some_and(|sessions| !sessions.contains(session_id))
            });
            let mut released: Vec<String> =
                removed.into_iter().filter(|cwd| !inner.owns(cwd)).collect();
            released.sort();
            released.dedup();
            released
        };
        let settings = self.settings.lock().unwrap().upgrade();
        let Some(settings) = settings else {
            return;
        };
        for cwd in released {
            crate::settings::release_project(&settings, Path::new(&cwd));
        }
    }
    fn set_settings(&self, settings: Option<&Arc<Settings>>) {
        *self.settings.lock().unwrap() = settings.map(Arc::downgrade).unwrap_or_default();
    }
}

pub(crate) struct ProjectOwnership {
    directory: Arc<AgentDirectory>,
    session: String,
    load: u64,
}
impl ProjectOwnership {
    async fn when_closed(self, closed: BoxFuture<'static, dim_agent_runtime::Result<()>>) {
        let _ = closed.await;
    }
}
impl Drop for ProjectOwnership {
    fn drop(&mut self) {
        self.directory.settle(&self.session, Some(self.load));
    }
}
pub(crate) struct AgentDirectoryPlugin;
impl Plugin for AgentDirectoryPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "AgentDirectory"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        let (attention_changes, _) = tokio::sync::broadcast::channel(ATTENTION_CHANGE_CAPACITY);
        let changes = attention_changes.clone();
        ctx.on::<dim_agent_capabilities::host::session_broadcast::AttentionChanged>(
            move |event, _| {
                let _ = changes.send(event.session_id.clone());
                async { Ok(None) }
            },
        )?;
        let family_environments =
            dim_agent_capabilities::environment::SessionEnvironmentResolver::new();
        ctx.provide_as::<dim_agent_capabilities::environment::SessionEnvironmentResolver>(
            family_environments.clone(),
        )?;
        let session_instructions = SessionInstructionInheritance::new(family_environments.clone());
        ctx.provide_as::<SessionInstructionInheritance>(session_instructions.clone())?;
        ctx.provide_as::<AgentDirectory>(Arc::new(AgentDirectory {
            attention_changes,
            family_environments,
            session_instructions,
            lineage: Mutex::new(HashMap::new()),
            inner: Mutex::new(Inner::default()),
            settings: Mutex::new(Weak::new()),
            finished: AtomicBool::new(false),
            persisted: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            paused: Mutex::new(Vec::new()),
            ctx: ctx.clone(),
            default_agent_id: OnceLock::new(),
            server_instance_id: uuid::Uuid::new_v4().to_string(),
        }))?;
        ctx.provide_as::<Sessions>(Arc::new(sessions::make_sessions_service(ctx.clone())))?;
        ctx.provide_as::<SessionPermissions>(Arc::new(sessions::make_permissions_service(
            ctx.clone(),
        )))?;
        Ok(())
    }
}

pub struct AgentIndex {
    pub(crate) directory: Arc<AgentDirectory>,
    activity: Arc<ProcessActivity>,
    builder: AgentBuilder,
    session_defaults: SessionConfig,
    selects_models: bool,
    ctx: OnceLock<Ctx>,
    loader: OnceLock<(Loader, Ctx)>,
    startup_timeout: Duration,
    records: Option<Arc<SessionStore>>,
    session_store: Option<Arc<SessionStore>>,
    settings: Option<Arc<Settings>>,
    host_platform: Option<Arc<dim_agent_capabilities::host_platform::HostPlatform>>,
    agent_ops: tokio::sync::Mutex<()>,
    stopping: CancellationToken,
    #[cfg(feature = "testing")]
    close_hold: Arc<Mutex<Option<Arc<crate::CloseHold>>>>,
    #[cfg(feature = "testing")]
    fork_prompt_hold: Arc<Mutex<Option<Arc<crate::ThreadTestHold>>>>,
    #[cfg(feature = "testing")]
    catalog_hold: Arc<Mutex<Option<Arc<crate::ThreadTestHold>>>>,
    #[cfg(feature = "testing")]
    external_publish_hold: Arc<Mutex<Option<Arc<crate::UnregisteredRemovalHold>>>>,
}
pub(crate) fn changes_nothing(request: &crate::agents::sessions::CallRequest) -> bool {
    matches!(
        (request.service.as_str(), request.method.as_str()),
        (
            "timelineContext",
            "waitPublished" | "waitDispatched" | "idle" | "lookup" | "state"
        ) | (
            "timeline",
            "branchId" | "ancestors" | "sequence" | "committed" | "hasPending" | "query"
        )
    )
}

pub(crate) async fn route_call(
    scope: &dim_agent_runtime::SessionScope,
    request: crate::agents::sessions::CallRequest,
) -> std::result::Result<Option<serde_json::Value>, RouteError> {
    match request.line_id {
        Some(line_id) => {
            scope
                .line_call(dim_agent_runtime::LineCall::new(
                    line_id,
                    request.service,
                    request.method,
                    request.args,
                ))
                .await
        }
        None => {
            scope
                .call(dim_agent_runtime::SessionCall::new(
                    request.service,
                    request.method,
                    request.args,
                ))
                .await
        }
    }
}

pub(crate) async fn configure_prompt(
    index: &AgentIndex,
    session_id: &str,
    line: &str,
    request: dim_agent_capabilities::prompt::PromptConfigure,
) -> std::result::Result<dim_agent_runtime::ConfigureOutcome, RouteError> {
    let routed =
        index
            .routed_session(session_id)
            .ok_or_else(|| RouteError::SessionUnavailable {
                session: session_id.to_owned(),
                reason: "the Session's scope is not provided".into(),
            })?;
    let reply = routed
        .scope()
        .line_call(dim_agent_runtime::LineCall::new(
            line,
            "prompt",
            "configure",
            vec![serde_json::to_value(request).expect("a prompt configure is data")],
        ))
        .await?;
    serde_json::from_value(reply.unwrap_or_default()).map_err(|error| RouteError::Owner {
        name: "prompt".into(),
        code: None,
        message: error.to_string(),
        data: None,
        reloading: false,
    })
}

fn held_line(
    routed: &dim_agent_runtime::RoutedSession,
    line: &str,
) -> dim_agent_runtime::Result<dim_agent_runtime::Line> {
    match routed.line(line) {
        Ok(line) => Ok(line),
        Err(error) => Err(match routed.selection(line) {
            dim_agent_runtime::LineSelection::Ended => AgentError::BranchEnded(line.to_owned()),
            dim_agent_runtime::LineSelection::Absent => AgentError::UnknownBranch(line.to_owned()),
            dim_agent_runtime::LineSelection::Closing | dim_agent_runtime::LineSelection::Live => {
                AgentError::Closed(error.to_string())
            }
        }),
    }
}

async fn session_history_page(
    line: &dim_agent_runtime::Line,
    branch: &str,
    after: u64,
    limit: usize,
    through: u64,
) -> dim_agent_runtime::Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    if after > 0 {
        line.batch_end(after).await?;
    }
    line.batch_end(through).await?;
    if after >= through || limit == 0 {
        return Ok(vec![]);
    }
    let mut from = after + 1;
    let mut wanted = limit;
    let mut events = Vec::new();
    loop {
        let reply = line
            .query(history_page_query(branch, from, through, wanted))
            .await?;
        let QueryOutput::Events { events: rows } = reply.result else {
            unreachable!("event selection returns events")
        };
        if rows.is_empty() {
            break;
        }
        events.extend(rows.into_iter().map(|row| row.event));
        let sequence = events.last().unwrap().sequence;
        if sequence >= through {
            break;
        }
        match line.batch_end(sequence).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => {}
            Err(error) => return Err(error),
        }
        from = sequence + 1;
        wanted = 1;
    }
    Ok(events)
}

async fn ended_page(
    session: &Session,
    branch: &str,
    after: u64,
    limit: usize,
    through: u64,
) -> dim_agent_runtime::Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
    let events = session
        .session_service::<dim_agent_capabilities::timeline_tree::TimelineTree>()?
        .read(
            branch.to_owned(),
            TimelineQuery {
                scope: TimelineQueryScope::Branch,
                include_publishing: false,
                from: Some(TimelinePosition {
                    branch_id: branch.into(),
                    sequence: after.saturating_add(1),
                }),
                through: Some(through),
                query: QuerySpec {
                    filter: None,
                    select: QuerySelect::Events,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(QueryPage {
                    limit: std::num::NonZeroU64::new(limit as u64)
                        .unwrap_or(std::num::NonZeroU64::MIN),
                    after: None,
                }),
            },
        )
        .await?;
    let dim_agent_runtime::QueryOutput::Events { events } = events.result else {
        unreachable!("an event read answers events")
    };
    Ok(events.into_iter().map(|row| row.event).collect())
}

fn history_page_query(branch: &str, from: u64, through: u64, limit: usize) -> TimelineQuery {
    TimelineQuery {
        scope: TimelineQueryScope::Branch,
        include_publishing: false,
        from: Some(TimelinePosition {
            branch_id: branch.into(),
            sequence: from,
        }),
        through: Some(through),
        query: QuerySpec {
            filter: None,
            select: QuerySelect::Events,
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: NonZeroU64::new(limit as u64).expect("a page keeps one fact"),
            after: None,
        }),
    }
}

impl AgentIndex {
    pub(crate) fn selects_models(&self) -> bool {
        self.selects_models
    }
    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.is_cancelled()
    }
    pub(crate) fn provider_service(&self) -> Option<Arc<ProviderService>> {
        self.selects_models
            .then(|| self.ctx.get()?.get::<ProviderService>())
            .flatten()
    }
    const SUMMARY_SCAN_MAX_FACTS: NonZeroU64 = NonZeroU64::new(256).unwrap();
    const SUMMARY_PREVIEW_CHARS: usize = 120;
    pub fn session_defaults(&self) -> &SessionConfig {
        &self.session_defaults
    }
    pub fn server_instance_id(&self) -> &str {
        &self.directory.server_instance_id
    }
    pub fn default_agent_id(&self) -> &str {
        self.directory
            .default_agent_id
            .get()
            .expect("AgentsPlugin apply fixed the default id")
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_close(&self) -> Arc<crate::CloseHold> {
        let hold = Arc::new(crate::CloseHold::default());
        *self.close_hold.lock().expect("close hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn uses(&self, id: &str) -> usize {
        self.directory.inner.lock().expect("agent index").uses(id)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_fork_prompt(&self) -> Arc<crate::ThreadTestHold> {
        let hold = Arc::new(crate::ThreadTestHold::new());
        *self.fork_prompt_hold.lock().expect("fork prompt hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_catalog_read(&self) -> Arc<crate::ThreadTestHold> {
        let hold = Arc::new(crate::ThreadTestHold::new());
        *self.catalog_hold.lock().expect("catalog hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn session_slot_counts(&self) -> (usize, usize) {
        let inner = self.directory.inner.lock().expect("agent index");
        let closed = inner
            .sessions
            .values()
            .filter(|slot| slot.closed.load(Ordering::Acquire))
            .count();
        (inner.sessions.len(), closed)
    }
    #[cfg(feature = "testing")]
    pub(crate) fn has_session_slot(&self, id: &str) -> bool {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .sessions
            .contains_key(id)
    }
    #[cfg(feature = "testing")]
    pub(crate) async fn unload_idle_now(&self) {
        let mut marks = HashMap::new();
        self.unload_idle(&mut marks).await;
        self.unload_idle(&mut marks).await;
    }
    pub fn default_host(&self) -> Option<Arc<AgentHost>> {
        self.host(Some(self.default_agent_id()))
    }
    pub fn hosts(&self) -> Vec<Arc<AgentHost>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .values()
            .map(|entry| entry.host.clone())
            .collect()
    }
    pub fn host(&self, agent_id: Option<&str>) -> Option<Arc<AgentHost>> {
        let id =
            agent_id.or_else(|| self.directory.default_agent_id.get().map(|id| id.as_str()))?;
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .get(id)
            .map(|entry| entry.host.clone())
    }
    pub(crate) fn owner(&self, agent_id: &str) -> Option<Option<String>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .get(agent_id)
            .map(|entry| entry.host.owner.clone())
    }
    pub(crate) async fn members(&self) -> dim_agent_runtime::Result<Option<Vec<(String, String)>>> {
        match &self.records {
            Some(records) => records.members().await.map(Some),
            None => Ok(None),
        }
    }
    pub(crate) fn unavailable_agent(&self, id: &str) -> Option<String> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .unavailable_agents
            .get(id)
            .cloned()
    }
    pub(crate) fn unavailable_session(&self, id: &str) -> Option<String> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .unavailable_sessions
            .get(id)
            .cloned()
    }
    pub fn session(&self, session_id: &str) -> Option<(Arc<AgentHost>, Session)> {
        let inner = self.directory.inner.lock().expect("agent index");
        for entry in inner.agents.values() {
            if let Some(session) = entry.host.agent.get_session(session_id) {
                return Some((entry.host.clone(), session));
            }
        }
        None
    }
    pub(crate) fn routed_session(&self, id: &str) -> Option<dim_agent_runtime::RoutedSession> {
        self.session(id)
            .and_then(|(host, _)| host.agent.routed_session(id))
    }
    pub(crate) fn host_line(
        host: &AgentHost,
        id: &str,
        line: &str,
    ) -> dim_agent_runtime::Result<dim_agent_runtime::Line> {
        let routed = host
            .agent
            .routed_session(id)
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        held_line(&routed, line)
    }
    pub(crate) fn line(
        &self,
        id: &str,
        line: &str,
    ) -> dim_agent_runtime::Result<dim_agent_runtime::Line> {
        let routed = self
            .routed_session(id)
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        held_line(&routed, line)
    }
    pub fn host_by_session(&self, session_id: &str) -> Option<Arc<AgentHost>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .owner(session_id)
    }
    pub fn version_of(&self, session_id: &str) -> Option<u32> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .versions
            .get(session_id)
            .map(|(_, version)| *version)
    }
    pub(crate) async fn resolved_version_of(
        &self,
        session_id: &str,
    ) -> dim_agent_runtime::Result<Option<u32>> {
        if let Some(version) = self.version_of(session_id) {
            return Ok(Some(version));
        }
        match &self.session_store {
            Some(store) => crate::storage::session_protocol_version(store, session_id).await,
            None => Ok(None),
        }
    }
    pub fn insert_version(&self, session_id: &str, agent_id: &str, version: u32) {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .versions
            .insert(session_id.to_owned(), (agent_id.to_owned(), version));
    }
    pub fn remove_version(&self, session_id: &str) {
        if self.session_store.is_some() {
            if let Some((_, slot)) = self.owned_slot(session_id) {
                slot.closed.store(true, Ordering::Release);
            }
            return;
        }
        self.slot(session_id).closed.store(true, Ordering::Release);
        let mut inner = self.directory.inner.lock().unwrap();
        inner.versions.remove(session_id);
        inner.sessions.remove(session_id);
    }
    async fn release_session_temp(&self, id: &str) {
        if let Some(platform) = &self.host_platform {
            let _ = platform
                .release_temp_scope(dim_agent_capabilities::host_platform::TempScopeRequest {
                    temp_scope: id.to_owned(),
                })
                .await;
        }
    }
    pub(crate) async fn close_session(&self, id: &str) -> dim_agent_runtime::Result<()> {
        #[cfg(feature = "testing")]
        let close_hold = self.close_hold.lock().expect("close hold").take();
        if let Some((_, slot)) = self.owned_slot(id) {
            slot.closing.store(true, Ordering::Release);
            #[cfg(feature = "testing")]
            if let Some(hold) = &close_hold {
                hold.admission.notify_one();
            }
            drop(slot.gate.clone().lock_owned().await);
        }
        let result = match self.session(id) {
            Some((_, session)) => session.close().await,
            None => match self
                .host_by_session(id)
                .and_then(|host| host.agent.get_session(id))
            {
                Some(session) => session.closed().await,
                None => Ok(()),
            },
        };
        self.release_session_temp(id).await;
        #[cfg(feature = "testing")]
        if let Some(hold) = close_hold {
            hold.wait().await;
        }
        self.remove_version(id);
        self.directory.settle(id, None);
        result
    }
    pub fn retain_versions(&self) {
        if self.session_store.is_some() {
            return;
        }
        let hosts = self.hosts();
        let mut inner = self.directory.inner.lock().expect("agent index");
        let closing = inner.closing.clone();
        let Inner {
            versions,
            unavailable_sessions,
            sessions,
            ..
        } = &mut *inner;
        versions.retain(|session, (agent, _)| {
            unavailable_sessions.contains_key(session)
                || closing.keys().any(|(id, _)| id == agent)
                || hosts.iter().any(|host| {
                    host.agent_id == *agent && host.agent.get_session(session).is_some()
                })
        });
        sessions.retain(|session, _| versions.contains_key(session));
    }
    pub fn session_count(&self) -> usize {
        self.hosts()
            .iter()
            .map(|host| host.agent.sessions().len())
            .sum()
    }
    pub(crate) fn running_sessions(&self) -> usize {
        self.hosts()
            .iter()
            .flat_map(|host| host.agent.sessions())
            .filter(|session| session.in_use().is_some())
            .count()
    }

    pub(crate) fn begin_drain(&self) {
        self.directory.draining.store(true, Ordering::Release);
    }

    pub(crate) fn abort_drain(&self) {
        self.directory.draining.store(false, Ordering::Release);
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.directory.draining.load(Ordering::Acquire)
    }

    pub(crate) fn quiesce(&self) {
        let paused: Vec<_> = self
            .hosts()
            .iter()
            .flat_map(|host| host.agent.sessions())
            .filter_map(|session| session.pause_if_idle())
            .collect();
        self.directory
            .paused
            .lock()
            .expect("paused sessions")
            .extend(paused);
    }

    pub(crate) fn admission_ctx(&self) -> &Ctx {
        &self.directory.ctx
    }

    async fn hold_session_use(&self) -> dim_agent_runtime::Result<tokio_util::sync::DropGuard> {
        let (admitted_tx, admitted_rx) = tokio::sync::oneshot::channel::<()>();
        let release = CancellationToken::new();
        let wait = release.clone();
        let guard = release.drop_guard();
        let activity = self.activity.clone();
        let ctx = self.admission_ctx().clone();
        let task = tokio::spawn(async move {
            let _ = ProcessActivity::keep_typed(&activity, &ctx, move || async move {
                let _ = admitted_tx.send(());
                wait.cancelled().await;
            })
            .await;
        });
        if admitted_rx.await.is_err() {
            drop(guard);
            let _ = task.await;
            return Err(AgentError::Reloading("process admission".into()));
        }
        Ok(guard)
    }

    pub fn list(&self) -> Vec<AgentInfo> {
        self.hosts()
            .into_iter()
            .filter(|host| host.owner.is_none())
            .map(|host| host.info())
            .collect()
    }

    pub async fn get(&self, agent_id: &str) -> dim_agent_runtime::Result<Option<AgentDetail>> {
        if let Some(host) = self.host(Some(agent_id)) {
            return Ok(host.owner.is_none().then(|| host.detail()));
        }
        let Some(records) = &self.records else {
            return Ok(None);
        };
        let Some(record) =
            crate::storage::postgres::agents::agent_record(records, agent_id).await?
        else {
            return Ok(None);
        };
        if record.owner.is_some()
            || crate::agents::external_agents::is_external_agent_id(&record.id)
        {
            return Ok(None);
        }
        let profile = record.profile.map_err(AgentError::Storage)?;
        Ok(Some(AgentDetail {
            agent_id: record.id,
            default: record.default,
            name: profile.name.clone(),
            description: profile.description.clone(),
            sessions: 0,
            driver: None,
            profile,
        }))
    }

    pub async fn update_profile(
        &self,
        agent_id: &str,
        profile: AgentProfile,
    ) -> Result<AgentDetail, AgentOpError> {
        self.check_profile(&profile)
            .map_err(AgentOpError::InvalidProfile)?;
        let _guard = self.agent_ops.lock().await;
        let live_host = {
            let inner = self.directory.inner.lock().expect("agent index");
            match inner.agents.get(agent_id) {
                Some(entry) => {
                    if entry.host.owner.is_some() {
                        return Err(AgentOpError::Unknown(agent_id.to_owned()));
                    }
                    if entry.host.default {
                        return Err(AgentOpError::Default);
                    }
                    if entry.host.is_external() {
                        return Err(AgentOpError::DriverManaged);
                    }
                    Some(entry.host.clone())
                }
                None => None,
            }
        };
        if let Some(host) = live_host {
            if let Some(records) = &self.records
                && !crate::storage::postgres::agents::update_agent_profile(
                    records, agent_id, &profile,
                )
                .await?
            {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            }
            host.set_profile(profile);
            return Ok(host.detail());
        }
        let Some(records) = &self.records else {
            return Err(AgentOpError::Unknown(agent_id.to_owned()));
        };
        let Some(record) =
            crate::storage::postgres::agents::agent_record(records, agent_id).await?
        else {
            return Err(AgentOpError::Unknown(agent_id.to_owned()));
        };
        if record.owner.is_some() {
            return Err(AgentOpError::Unknown(agent_id.to_owned()));
        }
        if record.default {
            return Err(AgentOpError::Default);
        }
        if crate::agents::external_agents::is_external_agent_id(&record.id) {
            return Err(AgentOpError::DriverManaged);
        }
        if !crate::storage::postgres::agents::update_agent_profile(records, agent_id, &profile)
            .await?
        {
            return Err(AgentOpError::Unknown(agent_id.to_owned()));
        }
        Ok(AgentDetail {
            agent_id: record.id,
            default: false,
            name: profile.name.clone(),
            description: profile.description.clone(),
            sessions: 0,
            driver: None,
            profile,
        })
    }

    pub async fn delete_agent(&self, agent_id: &str) -> Result<(), AgentOpError> {
        let _guard = self.agent_ops.lock().await;
        let has_live = {
            let inner = self.directory.inner.lock().expect("agent index");
            match inner.agents.get(agent_id) {
                Some(entry) => {
                    if entry.host.owner.is_some() {
                        return Err(AgentOpError::Unknown(agent_id.to_owned()));
                    }
                    if entry.host.default {
                        return Err(AgentOpError::Default);
                    }
                    if entry.host.is_external() {
                        return Err(AgentOpError::DriverManaged);
                    }
                    if !entry.host.agent.sessions().is_empty()
                        || inner.versions.values().any(|(owner, _)| owner == agent_id)
                    {
                        return Err(AgentOpError::InUse(agent_id.to_owned()));
                    }
                    true
                }
                None => false,
            }
        };
        if !has_live {
            let Some(records) = &self.records else {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            };
            let Some(record) =
                crate::storage::postgres::agents::agent_record(records, agent_id).await?
            else {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            };
            if record.owner.is_some() {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            }
            if record.default {
                return Err(AgentOpError::Default);
            }
            if crate::agents::external_agents::is_external_agent_id(&record.id) {
                return Err(AgentOpError::DriverManaged);
            }
            if self
                .directory
                .inner
                .lock()
                .expect("agent index")
                .versions
                .values()
                .any(|(owner, _)| owner == agent_id)
                || !records.member_sessions(agent_id).await?.is_empty()
            {
                return Err(AgentOpError::InUse(agent_id.to_owned()));
            }
            return match crate::storage::postgres::agents::delete_agent_if_unused(records, agent_id)
                .await?
            {
                AgentDeleteOutcome::Deleted => Ok(()),
                AgentDeleteOutcome::InUse => Err(AgentOpError::InUse(agent_id.to_owned())),
                AgentDeleteOutcome::Missing => Err(AgentOpError::Unknown(agent_id.to_owned())),
            };
        }
        if let Some(records) = &self.records
            && !records.member_sessions(agent_id).await?.is_empty()
        {
            return Err(AgentOpError::InUse(agent_id.to_owned()));
        }
        let entry = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let Some(entry) = inner.agents.get(agent_id) else {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            };
            if !entry.host.agent.sessions().is_empty()
                || inner.versions.values().any(|(owner, _)| owner == agent_id)
            {
                return Err(AgentOpError::InUse(agent_id.to_owned()));
            }
            let entry = inner.agents.remove(agent_id).expect("checked present");
            let key = (agent_id.to_owned(), entry.host.driver_generation());
            inner.closing.insert(key, entry.host.clone());
            entry
        };
        if let Some(records) = &self.records {
            match crate::storage::postgres::agents::delete_agent_if_unused(records, agent_id).await
            {
                Ok(AgentDeleteOutcome::Deleted) => {}
                Ok(AgentDeleteOutcome::InUse) => {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    let key = (agent_id.to_owned(), entry.host.driver_generation());
                    inner.closing.remove(&key);
                    inner.agents.insert(agent_id.to_owned(), entry);
                    return Err(AgentOpError::InUse(agent_id.to_owned()));
                }
                Ok(AgentDeleteOutcome::Missing) => {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    let key = (agent_id.to_owned(), entry.host.driver_generation());
                    inner.closing.remove(&key);
                    inner.agents.insert(agent_id.to_owned(), entry);
                    return Err(AgentOpError::Unknown(agent_id.to_owned()));
                }
                Err(error) => {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    let key = (agent_id.to_owned(), entry.host.driver_generation());
                    inner.closing.remove(&key);
                    inner.agents.insert(agent_id.to_owned(), entry);
                    return Err(error.into());
                }
            }
        }
        self.close_entry(entry).await
    }

    async fn install_default(self: &Arc<Self>) -> Result<(), AgentOpError> {
        let agent_id = self.default_agent_id().to_owned();
        if let Some(records) = &self.records
            && !self.directory.finished.swap(true, Ordering::SeqCst)
        {
            self.remove_unfinished(records).await;
        }
        let stored = match &self.records {
            Some(records) => records.agents().await?,
            None => vec![],
        };
        let owners = match &self.records {
            Some(records) => records.owners().await?,
            None => vec![],
        };
        if stored.is_empty() {
            if !self.running(&agent_id) {
                self.load(
                    agent_id,
                    true,
                    process_default(&self.session_defaults),
                    None,
                )
                .await?;
            }
        } else {
            for record in stored.into_iter().filter(|record| {
                !self.running(&record.id)
                    && !crate::agents::external_agents::is_external_agent_id(&record.id)
            }) {
                let profile = record
                    .profile
                    .and_then(|profile| self.check_profile(&profile).map(|_| profile))
                    .map(|profile| match record.default {
                        true => process_default(&self.session_defaults),
                        false => profile,
                    });
                let loaded = match profile {
                    Ok(profile) => self
                        .load(
                            record.id.clone(),
                            record.default,
                            profile,
                            record.owner.clone(),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error),
                };
                if let Err(error) = loaded {
                    tracing::error!(agent_id=%record.id, %error, "Stored Agent is unavailable");
                    self.directory
                        .inner
                        .lock()
                        .expect("agent index")
                        .unavailable_agents
                        .insert(record.id, error);
                }
            }
        }
        for owner in owners {
            if let Some((agent_id, version)) = &owner.owner {
                self.insert_version(&owner.session_id, agent_id, *version);
            }
            if let Some(error) = owner.error {
                tracing::error!(session_id=%owner.session_id, %error, "Invalid Session ownership");
                self.directory
                    .inner
                    .lock()
                    .unwrap()
                    .unavailable_sessions
                    .insert(owner.session_id, error);
            }
        }
        Ok(())
    }

    fn running(&self, agent_id: &str) -> bool {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .instances
            .keys()
            .any(|(id, _)| id == agent_id)
    }
    pub(crate) fn closed(&self, id: &str) -> bool {
        self.directory.inner.lock().expect("agent index").closed(id)
    }
    pub(crate) fn closing(&self, id: &str) -> bool {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .sessions
            .get(id)
            .is_some_and(|slot| slot.closing.load(Ordering::Acquire))
    }
    pub(crate) fn session_available(&self, id: &str) -> bool {
        self.host_by_session(id).is_some() && !self.closed(id)
    }
    pub(crate) async fn history_page(
        &self,
        id: &str,
        branch: &str,
        after: u64,
        limit: usize,
        through: u64,
    ) -> dim_agent_runtime::Result<Vec<Arc<dim_agent_types::AgentEvent>>> {
        let (_, session) = self
            .session(id)
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        if session.is_unloading() {
            return Err(AgentError::Storage("Session is unloading".into()));
        }
        let line = match ended_head(&session, branch) {
            Ok(Some(_)) => None,
            _ => self.line(id, branch).ok(),
        };
        let Some(line) = line else {
            return ended_page(&session, branch, after, limit, through).await;
        };
        match session_history_page(&line, branch, after, limit, through).await {
            Err(AgentError::UnknownBranch(_) | AgentError::BranchEnded(_)) => {
                ended_page(&session, branch, after, limit, through).await
            }
            page => page,
        }
    }
    pub(crate) fn has_session_store(&self) -> bool {
        self.session_store.is_some()
    }
    pub(crate) fn session_store(&self) -> Option<&SessionStore> {
        self.session_store.as_deref()
    }
    pub(crate) async fn catalog_updated_at(
        &self,
        session: &str,
    ) -> dim_agent_runtime::Result<Option<u64>> {
        match &self.session_store {
            Some(store) => store.catalog_updated_at(session).await,
            None => Ok(None),
        }
    }
    pub(crate) async fn model_update(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.slot(id).model_updates.clone().lock_owned().await
    }

    fn slot(&self, id: &str) -> Arc<SessionSlot> {
        self.directory.slot(id)
    }
    fn owned_slot(&self, id: &str) -> Option<(Arc<AgentHost>, Arc<SessionSlot>)> {
        let mut inner = self.directory.inner.lock().expect("agent index");
        let host = inner.owner(id)?;
        let slot = inner.sessions.entry(id.to_owned()).or_default().clone();
        Some((host, slot))
    }
    async fn member_environment(
        &self,
        id: &str,
        config: &SessionConfig,
    ) -> dim_agent_runtime::Result<Option<MemberEnvironment>> {
        if config.collaboration_role != CollaborationRole::Member {
            return Ok(None);
        }
        let leader = match self.directory.lineage(id) {
            MemberLineage::LocalParent(leader) => leader,
            MemberLineage::RemoteHosted => return Ok(None),
            MemberLineage::NonMember => {
                let store = self.session_store.as_ref().ok_or_else(|| {
                    AgentError::Storage(format!("Session {id} has no member relation store"))
                })?;
                match store.creation_record(id).await? {
                    (_, Some(leader)) => {
                        self.directory.record_local_parent(id, &leader);
                        leader
                    }
                    (_, None) => {
                        self.directory.record_remote_hosted(id);
                        return Ok(None);
                    }
                }
            }
        };
        let state = self.family_state(&leader).await?;
        Ok(Some(MemberEnvironment { leader, state }))
    }

    pub(crate) async fn family_state(
        &self,
        leader: &str,
    ) -> dim_agent_runtime::Result<Arc<Mutex<dim_agent_capabilities::environment::SessionEnvState>>>
    {
        if let Some(state) = self.directory.family_environments.live_state(leader) {
            return Ok(state);
        }
        if let Some((_, session)) = self.session(leader) {
            match session
                .session_service::<dim_agent_capabilities::environment::SessionEnvironments>()
            {
                Ok(environments) => {
                    let state =
                        dim_agent_capabilities::environment::shared_state(environments.as_ref());
                    return Ok(self
                        .directory
                        .family_environments
                        .get_or_insert_state(leader, || state));
                }
                Err(error)
                    if matches!(error, AgentError::InvalidInput(_))
                        || (matches!(error, AgentError::Reloading(_))
                            && matches!(
                                session.session_service::<PromptSources>(),
                                Ok(sources) if !prompt_sources::provides_environments(&sources)
                            )) =>
                {
                    let config = session.config().clone();
                    return Ok(self.directory.family_environments.get_or_insert_state(
                        leader,
                        || {
                            dim_agent_capabilities::environment::SessionEnvironments::fresh_state(
                                &config,
                            )
                        },
                    ));
                }
                Err(AgentError::Closed(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let store = self.session_store.as_ref().ok_or_else(|| {
            AgentError::Storage(format!("the parent session {leader} is not readable"))
        })?;
        let config = store.session_config(leader).await?.ok_or_else(|| {
            AgentError::Storage(format!("the parent session {leader} is not readable"))
        })?;
        Ok(self
            .directory
            .family_environments
            .get_or_insert_state(leader, || {
                dim_agent_capabilities::environment::SessionEnvironments::fresh_state(&config)
            }))
    }

    async fn seed_member_instructions(
        &self,
        id: &str,
        parent: &str,
    ) -> dim_agent_runtime::Result<()> {
        let seed = match self.session(parent) {
            Some((_, session)) => {
                match dim_agent_capabilities::host_config::instruction_seed(&session) {
                    Ok(seed) => seed,
                    Err(AgentError::Reloading(_) | AgentError::Closed(_)) => {
                        self.stored_instructions(parent).await?
                    }
                    Err(error) => return Err(error),
                }
            }
            None => self.stored_instructions(parent).await?,
        };
        self.directory.session_instructions.seed(id, seed);
        #[cfg(feature = "testing")]
        dim_agent_capabilities::prompt::testing::member_seeded(id).await;
        Ok(())
    }

    async fn stored_instructions(
        &self,
        parent: &str,
    ) -> dim_agent_runtime::Result<InheritanceSeed> {
        let store = self.session_store.as_ref().ok_or_else(|| {
            AgentError::Storage(format!("the parent Session {parent} is not readable"))
        })?;
        let config = store.session_config(parent).await?.ok_or_else(|| {
            AgentError::Storage(format!("the parent Session {parent} is not readable"))
        })?;
        let key = TimelineKey {
            session_id: parent.to_owned(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        };
        use dim_agent_runtime::TimelineStore;
        let through = store.timeline_store().head(&key).await?;
        let query = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(through),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["host-config/updated".into()],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["position.sequence".into(), "data".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        };
        let output = self
            .branch_query(parent, ROOT_BRANCH_ID, through, query)
            .await?;
        let QueryOutput::Rows { rows } = output else {
            return Ok(InheritanceSeed {
                modes: config.instructions,
                ..Default::default()
            });
        };
        let Some(row) = rows.into_iter().next() else {
            return Ok(InheritanceSeed {
                modes: config.instructions,
                ..Default::default()
            });
        };
        let [
            QueryValue::Value { value: sequence },
            QueryValue::Value { value },
        ] = row.values.as_slice()
        else {
            return Err(AgentError::Storage(
                "the parent Session's instruction switches are unreadable".into(),
            ));
        };
        let sequence = sequence.as_u64().ok_or_else(|| {
            AgentError::Storage("the parent Session's instruction switches are unreadable".into())
        })?;
        let snapshot: dim_agent_capabilities::host_config::Snapshot =
            serde_json::from_value(value.clone()).map_err(|error| {
                AgentError::Storage(format!(
                    "the parent Session's instruction switches are unreadable: {error}"
                ))
            })?;
        Ok(InheritanceSeed {
            version: sequence,
            modes: snapshot.effective_instructions(&config),
            generations: snapshot.instruction_generations(),
        })
    }

    pub(crate) async fn acquire(&self, id: &str) -> dim_agent_runtime::Result<SessionUse> {
        self.acquire_checked(id, None)
            .await
            .map_err(AcquireSessionError::into_agent_error)
    }

    async fn require_owned_slot_checked(
        &self,
        id: &str,
    ) -> std::result::Result<(Arc<AgentHost>, Arc<SessionSlot>), AcquireSessionError> {
        if let Some(reason) = self.unavailable_session(id) {
            return Err(AgentError::Storage(reason).into());
        }
        let Some((host, slot)) = self.owned_slot(id) else {
            let known_owner = {
                let inner = self.directory.inner.lock().expect("agent index");
                inner.versions.get(id).map(|(agent, _)| agent.clone())
            };
            let stored_owner = match known_owner {
                Some(agent_id) => Some(agent_id),
                None => match &self.session_store {
                    Some(store) => store.owner(id).await?,
                    None => None,
                },
            };
            if let Some(agent_id) = stored_owner
                && let Some(driver_id) =
                    crate::agents::external_agents::external_driver_id(&agent_id)
            {
                let transitioning = self
                    .directory
                    .inner
                    .lock()
                    .expect("agent index")
                    .is_external_transitioning(&agent_id);
                if transitioning {
                    return Err(AgentError::Reloading(format!("external agent {agent_id}")).into());
                }
                return Err(AcquireSessionError::ExternalDriverUnavailable {
                    session_id: id.to_owned(),
                    agent_id: agent_id.clone(),
                    driver_id: driver_id.to_owned(),
                });
            }
            if let Some(store) = &self.session_store
                && store.has_records(id).await?
            {
                return Err(
                    AgentError::Storage(format!("Session {id} has no available owner")).into(),
                );
            }
            return Err(AgentError::Closed(id.into()).into());
        };
        Ok((host, slot))
    }

    pub(crate) async fn read_session(
        self: &Arc<Self>,
        id: &str,
    ) -> dim_agent_runtime::Result<SessionRead> {
        let slot = match self.require_owned_slot_checked(id).await {
            Ok((_, slot)) => slot,
            Err(AcquireSessionError::ExternalDriverUnavailable { .. }) => self.slot(id),
            Err(AcquireSessionError::Runtime(error)) => return Err(error),
        };
        let gate = slot.gate.clone().lock_owned().await;
        let target = self.observe_slot(id, slot);
        let session = match target.lifecycle() {
            ThreadTargetLifecycle::Closed | ThreadTargetLifecycle::Deleted => {
                return Err(AgentError::Closed(id.into()));
            }
            ThreadTargetLifecycle::Live(session) => Some(session),
            ThreadTargetLifecycle::Unloaded => None,
        };
        Ok(SessionRead {
            _gate: gate,
            target,
            session,
        })
    }

    pub(crate) async fn acquire_checked(
        &self,
        id: &str,
        expected_cwd: Option<&std::path::Path>,
    ) -> std::result::Result<SessionUse, AcquireSessionError> {
        let activity = Arc::new(self.hold_session_use().await?);
        let (host, slot) = self.require_owned_slot_checked(id).await?;
        if self.stopping.is_cancelled() {
            return Err(AgentError::Reloading("process admission".into()).into());
        }
        let gate = tokio::select! {
            biased;
            _ = self.stopping.cancelled() => {
                return Err(AgentError::Reloading("process admission".into()).into());
            }
            gate = slot.gate.clone().lock_owned() => gate,
        };
        if slot.closed.load(Ordering::Acquire) {
            return Err(AgentError::Closed(id.into()).into());
        }
        if self.stopping.is_cancelled() {
            return Err(AgentError::Reloading("process admission".into()).into());
        }
        let (session, _gate, activity, effective_cwd) = match host.agent.get_session(id) {
            Some(session) => {
                let member = self.member_environment(id, session.config()).await?;
                let inherited = member.as_ref().map(|member| {
                    crate::environment::session::inherited_from_state(
                        session.config(),
                        &member.state,
                    )
                });
                if let Some(expected) = expected_cwd {
                    check_expected_cwd(
                        effective_attach_cwd(session.config(), inherited.as_ref()),
                        expected,
                    )
                    .await?;
                }
                let effective_cwd = match inherited {
                    Some(Ok(inherited)) => inherited.cwd().to_owned(),
                    Some(Err(_)) | None => session.config().cwd.clone(),
                };
                (session, gate, activity, effective_cwd)
            }
            None if self.session_store.is_some() => {
                if slot.closing.load(Ordering::Acquire) {
                    return Err(AgentError::Closed(id.into()).into());
                }
                let config = self
                    .session_store
                    .as_ref()
                    .unwrap()
                    .session_config(id)
                    .await?
                    .ok_or_else(|| AgentError::Storage(format!("unknown session {id}")))?;
                let member = self.member_environment(id, &config).await?;
                if let Some(member) = &member {
                    self.seed_member_instructions(id, &member.leader).await?;
                }
                let inherited = member.as_ref().map(|member| {
                    crate::environment::session::inherited_from_state(&config, &member.state)
                });
                if let Some(expected) = expected_cwd {
                    check_expected_cwd(effective_attach_cwd(&config, inherited.as_ref()), expected)
                        .await?;
                }
                let (effective_cwd, effective_environments, effective_on_demand, local_cwd) =
                    match inherited {
                        Some(Ok(inherited)) => (
                            inherited.cwd().to_owned(),
                            inherited.stored(),
                            inherited.on_demand_envs(),
                            inherited.local_cwd().map(str::to_owned),
                        ),
                        Some(Err(_)) => (
                            config.cwd.clone(),
                            config.environments.clone(),
                            config.on_demand_envs.clone(),
                            None,
                        ),
                        None => (
                            config.cwd.clone(),
                            config.environments.clone(),
                            config.on_demand_envs.clone(),
                            local_project_cwd(&config),
                        ),
                    };
                let mut ownership = None;
                if let Some(settings) = &self.settings
                    && let Some(local_cwd) = local_cwd
                    && self
                        .check_local_cwd(std::path::Path::new(&local_cwd))
                        .is_ok()
                {
                    settings
                        .authorize_project(
                            crate::settings::AuthorizeProject {
                                cwd: local_cwd.clone(),
                            },
                            dim_agent_capabilities::host::cancelled_on(&self.stopping),
                        )
                        .await
                        .map_err(|error| {
                            AgentError::fault("project authorization", error.to_string())
                        })?;
                    ownership = Some(self.directory.own(id, &host.agent_id, &local_cwd));
                }
                let version = self
                    .version_of(id)
                    .unwrap_or(crate::protocol::PROTOCOL_VERSION);
                let mut options = RestoreSessionOptions::default().protocol_version(version);
                if member.is_some() {
                    options = options.environments(
                        effective_cwd.clone(),
                        effective_environments,
                        effective_on_demand,
                    );
                }
                let state_hold = member.map(|member| member.state);
                let host = host.clone();
                let slot = slot.clone();
                let directory = self.directory.clone();
                let restoring = id.to_owned();
                let ctx = self
                    .ctx
                    .get()
                    .expect("AgentsPlugin apply sets its context")
                    .clone();
                tokio::spawn(async move {
                    let session = match host
                        .agent
                        .restore_session(restoring.clone(), options)
                        .await
                    {
                        Ok(session) => session,
                        Err(error) => {
                            drop(state_hold);
                            directory.family_environments.prune();
                            return Err(error);
                        }
                    };
                    if slot.closing.load(Ordering::Acquire) {
                        if let Err(error) = session.close().await {
                            tracing::warn!(%error, session_id = %restoring, "Restored Session close failed");
                        }
                        drop(session);
                        drop(state_hold);
                        directory.family_environments.prune();
                        return Err(AgentError::Closed(restoring));
                    }
                    drop(state_hold);
                    if let Some(ownership) = ownership {
                        tokio::spawn(ownership.when_closed(session.closed()));
                    }
                    ctx.parallel(SessionRestored {
                        agent_id: host.agent_id.clone(),
                        session_id: restoring,
                    })
                    .await?;
                    Ok::<_, AgentError>((session, gate, activity, effective_cwd))
                })
                .await
                .map_err(|error| AgentError::fault("Session restoration", error.to_string()))
                .and_then(|restored| restored)?
            }
            None => return Err(AgentError::Closed(id.into()).into()),
        };
        slot.uses.fetch_add(1, Ordering::AcqRel);
        slot.acquired.fetch_add(1, Ordering::AcqRel);
        Ok(SessionUse {
            host,
            session,
            effective_cwd,
            slot: slot.clone(),
            _activity: activity,
        })
    }
    async fn unload_idle(&self, marks: &mut HashMap<String, (Arc<SessionSlot>, u64)>) {
        let _ = ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            let mut next = HashMap::new();
            for host in self.hosts() {
                for session in host.agent.sessions() {
                    if self.stopping.is_cancelled() {
                        return;
                    }
                    let id = session.id();
                    let Some(slot) = self
                        .directory
                        .inner
                        .lock()
                        .expect("agent index")
                        .sessions
                        .get(id)
                        .cloned()
                    else {
                        continue;
                    };
                    let acquired = slot.acquired.load(Ordering::Acquire);
                    let awaiting_attach = slot.awaiting_attach.lock().unwrap().as_ref()
                        .is_some_and(|closed| !closed.is_cancelled());
                    if awaiting_attach || slot.closed.load(Ordering::Acquire)
                        || slot.uses.load(Ordering::Acquire) > 0
                    {
                        continue;
                    }
                    if marks.get(id).is_some_and(|(_, marked)| *marked == acquired)
                        && let Ok(_gate) = slot.gate.try_lock()
                        && slot.acquired.load(Ordering::Acquire) == acquired
                    {
                        match session.unload_if_idle().await {
                            Ok(true) => {
                                tracing::debug!(session_id = id, "Idle Session unloaded");
                                self.directory.settle(id, None);
                                continue;
                            }
                            Ok(false) => {}
                            Err(error) => {
                                tracing::warn!(session_id = id, %error, "Idle Session unload failed");
                                continue;
                            }
                        }
                    }
                    next.insert(id.to_owned(), (slot, acquired));
                }
            }
            *marks = next;
            self.directory.inner.lock().expect("agent index").sweep();
            self.directory.family_environments.prune();
        })
        .await;
    }

    pub(crate) async fn session_catalog(
        &self,
        request: crate::protocol::Catalog,
        agent: Option<String>,
        version: u32,
        cancel: CancellationToken,
    ) -> dim_agent_runtime::Result<crate::protocol::CatalogResult> {
        let store = self
            .session_store
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("a catalog needs the native store".into()))?;
        let hosts: Vec<String> = self
            .hosts()
            .into_iter()
            .map(|host| host.agent_id.clone())
            .collect();
        if hosts.is_empty() {
            return Ok(crate::protocol::CatalogResult {
                sessions: Vec::new(),
                next_cursor: None,
            });
        }
        let closed: HashSet<String> = self
            .directory
            .inner
            .lock()
            .expect("agent index")
            .sessions
            .iter()
            .filter(|(_, slot)| slot.closed.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect();
        let excluded: Vec<String> = if request.include_closed {
            Vec::new()
        } else {
            closed.iter().cloned().collect()
        };
        let stop = cancel.clone();
        let mut page = store
            .catalog(
                request,
                agent,
                version,
                hosts,
                excluded,
                Arc::new(move || {
                    let stop = stop.clone();
                    Box::pin(async move {
                        stop.cancelled().await;
                        Ok(())
                    })
                }),
            )
            .await?;
        #[cfg(feature = "testing")]
        {
            let catalog_hold = self.catalog_hold.lock().expect("catalog hold").take();
            if let Some(hold) = catalog_hold {
                hold.mark_entered();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled("storage read".into())),
                    _ = hold.wait_released() => {}
                }
            }
        }
        for summary in &mut page.sessions {
            summary.closed = closed.contains(&summary.session.session_id);
            let Some((_, session)) = self.session(&summary.session.session_id) else {
                summary.attention = Some(SessionAttention::default());
                continue;
            };
            summary.attention = Some(SessionAttention::read(&session));
            if let Ok(directory) = crate::agents::session_tree::directory(&session) {
                summary.branches = Some(crate::protocol::BranchSummary::from_directory(&directory));
            }
            match default_line(&session).and_then(|default| {
                self.line(&summary.session.session_id, &default)
                    .and_then(|line| line.context().state())
            }) {
                Ok(state) => summary.session.running = state.running,
                Err(_) if session.is_unloading() => {}
                Err(error) => {
                    tracing::warn!(session_id=%summary.session.session_id, %error, "Session state was not read for the catalog");
                }
            }
        }
        let managed = self.ctx.get().and_then(|ctx| ctx.get::<ManagedWorktrees>());
        if !page.sessions.is_empty()
            && let Some(managed) = &managed
        {
            let sessions: Vec<String> = page
                .sessions
                .iter()
                .map(|summary| summary.session.session_id.clone())
                .collect();
            match managed.session_sources(&sessions, &cancel).await {
                Ok(sources) => {
                    let sources: HashMap<_, _> = sources.into_iter().collect();
                    for summary in &mut page.sessions {
                        summary.source_cwd = sources.get(&summary.session.session_id).cloned();
                    }
                }
                Err(crate::environment::worktrees::WorktreeError::Interrupted(reason)) => {
                    return Err(AgentError::Cancelled(reason));
                }
                Err(error) => {
                    tracing::warn!(
                        error = error.message(),
                        "worktree sources were not read for the catalog"
                    );
                }
            }
        }
        Ok(page)
    }

    pub(crate) fn visible_host_ids(&self) -> Vec<String> {
        self.hosts()
            .into_iter()
            .map(|host| host.agent_id.clone())
            .collect()
    }

    pub(crate) fn observe_thread_target(self: &Arc<Self>, id: &str) -> ThreadTargetGuard {
        self.observe_slot(id, self.slot(id))
    }

    fn observe_slot(self: &Arc<Self>, id: &str, slot: Arc<SessionSlot>) -> ThreadTargetGuard {
        ThreadTargetGuard {
            index: self.clone(),
            id: id.to_owned(),
            slot: Some(slot),
        }
    }

    pub(crate) async fn session_workspace_summaries(
        &self,
        request: crate::protocol::WorkspaceSummaries,
        version: u32,
        cancel: CancellationToken,
    ) -> dim_agent_runtime::Result<crate::protocol::WorkspaceSummariesResult> {
        let store = self.session_store.as_ref().ok_or_else(|| {
            AgentError::InvalidInput("a workspace aggregate needs the native store".into())
        })?;
        let hosts = self
            .hosts()
            .into_iter()
            .map(|host| host.agent_id.clone())
            .collect();
        let closed: Vec<String> = self
            .directory
            .inner
            .lock()
            .expect("agent index")
            .sessions
            .iter()
            .filter(|(_, slot)| slot.closed.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect();
        store
            .workspace_summaries(request, version, hosts, closed, cancel)
            .await
    }

    pub(crate) async fn session_title(
        &self,
        session_id: &str,
    ) -> Option<crate::protocol::TitleFields> {
        self.session_store
            .as_ref()?
            .metadata(session_id)
            .await
            .ok()
            .map(Into::into)
    }

    pub(crate) async fn session_record(
        &self,
        host: &AgentHost,
        session: &Session,
        version: u32,
    ) -> dim_agent_runtime::Result<crate::protocol::SessionRecord> {
        let title = if version >= 3 {
            Some(self.session_title(session.id()).await.unwrap_or_default())
        } else {
            None
        };
        let (origin, parent_session_id) = match (&self.session_store, version >= 3) {
            (Some(store), true) => match store.creation_record(session.id()).await {
                Ok((origin, parent)) => (Some(origin), parent),
                Err(_) => (None, None),
            },
            _ => (None, None),
        };
        let archived_at = match (&self.session_store, version >= 3) {
            (Some(store), true) => crate::storage::session_archived_at(store, session.id())
                .await
                .ok()
                .flatten(),
            (None, true) => self.archived_at_in_memory(session.id()),
            _ => None,
        };
        let position = self.session_position(session, version)?;
        Ok(crate::protocol::SessionRecord {
            info: crate::protocol::SessionInfo {
                session_id: session.id().to_owned(),
                cwd: session.config().cwd.clone(),
                model: dim_agent_types::ModelId {
                    provider_id: session.config().model.provider_id.clone(),
                    model_id: session.config().model.model_id.clone(),
                },
                created_at: session.created_at(),
                running: position.running,
                sequence: position.sequence,
                attached_clients: 0,
                agent_id: (version >= 3).then(|| host.agent_id.clone()),
                origin,
                parent_session_id,
                archived_at,
                title,
            },
            default_branch: position.default_branch,
            turn_id: position.turn_id,
        })
    }

    pub(crate) fn session_position(
        &self,
        session: &Session,
        version: u32,
    ) -> dim_agent_runtime::Result<SessionPosition> {
        let directory = session_tree::directory(session)?;
        let head = |id: &str| {
            directory
                .lines
                .iter()
                .find(|line| line.info.id == id)
                .map(|line| line.head)
                .ok_or_else(|| AgentError::UnknownBranch(id.into()))
        };
        let default = directory.default;
        let line = self.line(session.id(), &default)?;
        let state = line.context().state().ok();
        Ok(SessionPosition {
            sequence: head(ROOT_BRANCH_ID)?,
            running: state.as_ref().is_some_and(|state| state.running),
            default_branch: crate::protocol::BranchCursor {
                sequence: head(&default)?,
                branch_id: default,
            },
            turn_id: if version >= 3 {
                state.and_then(|state| state.turn_id)
            } else {
                None
            },
        })
    }

    pub(crate) async fn session_summary(
        &self,
        id: &str,
        cutoff: SummaryCutoff,
        created_at: u64,
    ) -> dim_agent_runtime::Result<(Option<String>, u64)> {
        let query = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(cutoff.preview_through),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::In {
                    value: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    values: vec!["input/message".into()],
                }),
                select: QuerySelect::Fields {
                    fields: vec![
                        "data.user.content[].type".into(),
                        "data.user.content[].text".into(),
                    ],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: Self::SUMMARY_SCAN_MAX_FACTS,
                after: None,
            }),
        };
        let result = self
            .branch_query(id, ROOT_BRANCH_ID, cutoff.preview_through, query)
            .await?;
        let QueryOutput::Rows { rows } = result else {
            unreachable!("field selection returns rows")
        };
        let preview = rows
            .iter()
            .find_map(|row| match row.values.as_slice() {
                [QueryValue::Missing, QueryValue::Missing] => None,
                [
                    QueryValue::Elements { values: kinds },
                    QueryValue::Elements { values: texts },
                ] => Some((kinds, texts)),
                _ => unreachable!("user content projections retain array positions"),
            })
            .and_then(|(kinds, texts)| {
                let text = kinds
                    .iter()
                    .zip(texts)
                    .filter_map(|(kind, text)| match (kind, text) {
                        (
                            QueryValue::Value {
                                value: serde_json::Value::String(kind),
                            },
                            QueryValue::Value {
                                value: serde_json::Value::String(text),
                            },
                        ) if kind == "text" => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty())
                    .then(|| crate::storage::truncate_preview(&text, Self::SUMMARY_PREVIEW_CHARS))
            });
        let latest = self
            .latest_activity(id, &cutoff.default, cutoff.activity_through)
            .await?;
        let opening = if latest.is_none() && cutoff.default != ROOT_BRANCH_ID {
            self.opening_time(id, &cutoff.default, cutoff.activity_through)
                .await?
        } else {
            None
        };
        let updated_at =
            crate::storage::activity_time(latest, opening, &cutoff.default, || Ok(created_at))?;
        Ok((preview, updated_at))
    }

    async fn latest_activity(
        &self,
        id: &str,
        default: &str,
        through: u64,
    ) -> dim_agent_runtime::Result<Option<u64>> {
        let query = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(through),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        QueryFilter::In {
                            value: QueryOperand::Field {
                                path: "kind".into(),
                            },
                            values: crate::storage::ACTIVITY_KINDS
                                .iter()
                                .map(|kind| (*kind).into())
                                .collect(),
                        },
                        QueryFilter::Or {
                            conditions: vec![
                                QueryFilter::Not {
                                    condition: Box::new(QueryFilter::In {
                                        value: QueryOperand::Field {
                                            path: "kind".into(),
                                        },
                                        values: vec!["input/message".into()],
                                    }),
                                },
                                QueryFilter::Present {
                                    value: QueryOperand::Field {
                                        path: "data.user".into(),
                                    },
                                },
                            ],
                        },
                    ],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["create_at".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        };
        let result = self.branch_query(id, default, through, query).await?;
        let QueryOutput::Rows { rows } = result else {
            unreachable!("field selection returns rows")
        };
        Ok(rows.first().map(Self::event_timestamp))
    }

    async fn opening_time(
        &self,
        id: &str,
        branch: &str,
        through: u64,
    ) -> dim_agent_runtime::Result<Option<u64>> {
        let query = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(through),
            include_publishing: false,
            query: QuerySpec {
                filter: None,
                select: QuerySelect::Fields {
                    fields: vec!["create_at".into()],
                },
                group_by: vec![],
                pick: Some(QueryPick::First),
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        };
        let result = self.branch_query(id, branch, through, query).await?;
        let QueryOutput::Rows { rows } = result else {
            unreachable!("field selection returns rows")
        };
        Ok(rows.first().map(Self::event_timestamp))
    }

    async fn branch_query(
        &self,
        id: &str,
        branch: &str,
        through: u64,
        query: TimelineQuery,
    ) -> dim_agent_runtime::Result<QueryOutput> {
        let loaded = match self.session(id) {
            Some((_, session)) => match session.line(branch) {
                Ok(line) => match line.query(query.clone()).await {
                    Ok(reply) => Some(reply.result),
                    Err(_) if session.is_unloading() => None,
                    Err(error) => return Err(error),
                },
                Err(AgentError::Reloading(_)) => None,
                Err(_) if session.is_unloading() => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        if let Some(result) = loaded {
            return Ok(result);
        }
        let store = self
            .session_store
            .as_ref()
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        let scope = TimelineReadScope {
            key: TimelineKey {
                session_id: id.into(),
                branch_id: branch.into(),
            },
            through,
            segments: vec![TimelineReadSegment {
                branch_id: branch.into(),
                from: 1,
                through,
                stored_through: through,
                tail: vec![],
            }],
        };
        Ok(store.query(&scope, &query.query, query.page).await?.result)
    }

    fn event_timestamp(row: &QueryRow) -> u64 {
        let [QueryValue::Value { value: timestamp }] = row.values.as_slice() else {
            unreachable!("event has a creation timestamp")
        };
        timestamp
            .as_u64()
            .expect("event creation timestamp is unsigned")
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    pub(crate) async fn prepare_session(
        &self,
        host: &AgentHost,
        config: &SessionConfig,
        version: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
        launch: Option<LaunchKeyInput>,
    ) -> Option<(String, CreateSessionOptions, Option<ProjectOwnership>)> {
        let store = self.session_store.clone()?;
        let stored = config.clone();
        let agent_id = host.agent_id.clone();
        let leader = leader.map(str::to_owned);
        Some(
            self.prepared(local_project_cwd(config), &host.agent_id, move |id| {
                Box::pin(async move {
                    store
                        .create_owned_session_with_launch(
                            &id,
                            &stored,
                            &agent_id,
                            version,
                            leader.as_deref(),
                            origin,
                            worktree,
                            launch,
                        )
                        .await
                })
            }),
        )
    }
    fn prepared<F>(
        &self,
        local_cwd: Option<String>,
        agent: &str,
        step: F,
    ) -> (String, CreateSessionOptions, Option<ProjectOwnership>)
    where
        F: FnOnce(String) -> BoxFuture<'static, dim_agent_runtime::Result<()>> + Send + 'static,
    {
        let id = uuid::Uuid::new_v4().to_string();
        let settings = self.settings.clone();
        let stopping = self.stopping.clone();
        let ownership = settings
            .as_ref()
            .and(local_cwd.as_deref())
            .map(|cwd| self.directory.own(&id, agent, cwd));
        let options = CreateSessionOptions::default().prepare(id.clone(), move |id: String| {
            Box::pin(async move {
                if let Some(settings) = settings
                    && let Some(cwd) = local_cwd
                {
                    settings
                        .authorize_project(
                            crate::settings::AuthorizeProject { cwd },
                            dim_agent_capabilities::host::cancelled_on(&stopping),
                        )
                        .await
                        .map_err(|error| {
                            AgentError::fault("project authorization", error.to_string())
                        })?;
                }
                step(id).await
            })
        });
        (id, options, ownership)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    pub(crate) async fn create_with_worktree<F>(
        self: &Arc<Self>,
        host: &Arc<AgentHost>,
        config: SessionConfig,
        version: u32,
        origin: SessionOrigin,
        request: Option<CreateWorktree>,
        launch: Option<LaunchKeyInput>,
        directories: DirectoryRequest,
        finish: F,
    ) -> Result<(Session, SessionUse, Option<CreatedWorktreeReply>), CreateSessionError>
    where
        F: FnOnce(Session) -> BoxFuture<'static, Result<(), CreateSessionError>> + Send + 'static,
    {
        Ok(self
            .start_with_worktree(
                host,
                config,
                version,
                origin,
                request,
                launch,
                directories,
                finish,
            )
            .await?
            .adopt())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    pub(crate) async fn start_with_worktree<F>(
        self: &Arc<Self>,
        host: &Arc<AgentHost>,
        mut config: SessionConfig,
        version: u32,
        origin: SessionOrigin,
        request: Option<CreateWorktree>,
        launch: Option<LaunchKeyInput>,
        directories: DirectoryRequest,
        finish: F,
    ) -> Result<PendingSession, CreateSessionError>
    where
        F: FnOnce(Session) -> BoxFuture<'static, Result<(), CreateSessionError>> + Send + 'static,
    {
        let Some(request) = request else {
            let started = self
                .start_session(
                    host,
                    config,
                    version,
                    origin,
                    None,
                    launch,
                    directories,
                    finish,
                )
                .await?;
            return Ok(PendingSession::Session(started));
        };
        let Some(managed) = self.ctx.get().and_then(|ctx| ctx.get::<ManagedWorktrees>()) else {
            return Err(CreateSessionError::Worktree(WorktreeError::Unavailable(
                "This daemon has no managed worktree root".into(),
            )));
        };
        let source = PathBuf::from(&config.cwd);
        let index = self.clone();
        let host = host.clone();
        let created = managed
            .create(source, request.base, request.branch, move |created| {
                let reply = created.reply();
                let prepared = created.prepared.clone();
                let index = index.clone();
                let host = host.clone();
                Box::pin(async move {
                    config.cwd = prepared.subtree.to_string_lossy().into_owned();
                    if let Some(environments) = &mut config.environments
                        && let Some(local) = environments.envs.get_mut("local")
                    {
                        local.cwd = config.cwd.clone();
                    }
                    let mut launch = launch;
                    if let Some(input) = &mut launch {
                        input.worktree = serde_json::to_string(&reply).ok();
                    }
                    index
                        .start_session(
                            &host,
                            config,
                            version,
                            origin,
                            Some(prepared),
                            launch,
                            directories,
                            finish,
                        )
                        .await
                })
            })
            .await;
        match created {
            Ok(creation) => Ok(PendingSession::Worktree(Box::new(creation))),
            Err(WorktreeCreateError::Worktree(error)) => Err(CreateSessionError::Worktree(error)),
            Err(WorktreeCreateError::Start(error)) => Err(error),
        }
    }

    async fn initial_directories(
        &self,
        host: &AgentHost,
        config: &SessionConfig,
        (paths, closed): DirectoryRequest,
    ) -> Result<InitialDirectories, RpcError> {
        if paths.is_empty() {
            return Ok(InitialDirectories::default());
        }
        if config
            .environments
            .as_ref()
            .is_some_and(|env| env.envs.len() != 1 || !env.envs.contains_key("local"))
        {
            return Err(RpcError::invalid(
                "Additional directories require a local-only Session",
            ));
        }
        let ctx = self.ctx.get().ok_or_else(RpcError::reloading)?;
        let roots = crate::permissions::session_grants::validate_directories(
            ctx,
            host.is_external(),
            PathBuf::from(&config.cwd),
            paths,
        )
        .await?;
        Ok(InitialDirectories {
            awaiting_attach: (!roots.is_empty()).then_some(closed),
            roots,
        })
    }

    fn seed_directories(&self, id: &str, directories: InitialDirectories) {
        if !directories.roots.is_empty() {
            let slot = self.slot(id);
            *slot.additional_directories.roots.lock().unwrap() = directories.roots;
            *slot.awaiting_attach.lock().unwrap() = directories.awaiting_attach;
        }
    }

    pub(crate) fn check_local_cwd(&self, cwd: &std::path::Path) -> Result<(), RpcError> {
        let Some(storage) = self
            .ctx
            .get()
            .and_then(|ctx| ctx.get::<dim_agent_capabilities::file_storage::FileStorage>())
        else {
            return Ok(());
        };
        dim_agent_capabilities::file_storage::check_workspace_boundary(&storage, cwd)
            .map_err(|error| RpcError::invalid(error.to_string()))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    async fn start_session<F>(
        self: &Arc<Self>,
        host: &Arc<AgentHost>,
        config: SessionConfig,
        version: u32,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
        launch: Option<LaunchKeyInput>,
        directories: DirectoryRequest,
        finish: F,
    ) -> Result<StartedSession, CreateSessionError>
    where
        F: FnOnce(Session) -> BoxFuture<'static, Result<(), CreateSessionError>> + Send + 'static,
    {
        if let Some(local_cwd) = local_project_cwd(&config) {
            self.check_local_cwd(std::path::Path::new(&local_cwd))
                .map_err(CreateSessionError::Rpc)?;
        }
        let directories = self
            .initial_directories(host, &config, directories)
            .await
            .map_err(CreateSessionError::Rpc)?;
        let (session, held) = self
            .create_session_with_launch(
                host,
                config,
                version,
                None,
                origin,
                worktree,
                launch,
                directories,
            )
            .await
            .map_err(CreateSessionError::Agent)?;
        let mut cleanup = SessionCleanup::armed(self, session.id());
        if let Err(error) = finish(session.clone()).await {
            if let Err(rollback) = self.rollback(session.id()).await {
                cleanup.disarm();
                return Err(CreateSessionError::Agent(rollback));
            }
            cleanup.disarm();
            return Err(error);
        }
        Ok(StartedSession {
            session,
            cleanup,
            held,
        })
    }

    pub(crate) async fn reclaim_launch_key(
        &self,
        launch_id: String,
        fingerprint: String,
        expected_created_at_ms: i64,
        now_ms: i64,
        lease_ms: i64,
    ) -> dim_agent_runtime::Result<Option<LaunchKeyRecord>> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store
            .reclaim_launch_key(
                launch_id,
                fingerprint,
                expected_created_at_ms,
                now_ms,
                lease_ms,
            )
            .await
    }

    pub(crate) fn launch_flights(&self) -> Option<Arc<Mutex<HashMap<String, u64>>>> {
        self.records
            .as_ref()
            .map(|records| records.launch_flights())
    }

    pub(crate) async fn launch_key(
        &self,
        launch_id: String,
    ) -> dim_agent_runtime::Result<Option<LaunchKeyRecord>> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store.launch_key(LaunchKeyLookup::Launch(launch_id)).await
    }

    pub(crate) async fn reserve_launch_key(
        &self,
        launch_id: String,
        fingerprint: String,
        now_ms: i64,
    ) -> dim_agent_runtime::Result<Option<LaunchKeyRecord>> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store
            .reserve_launch_key(launch_id, fingerprint, now_ms)
            .await
    }

    pub(crate) async fn delete_launch_key(
        &self,
        launch_id: String,
        session_id: String,
        created_at_ms: i64,
    ) -> dim_agent_runtime::Result<()> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store
            .delete_launch_key(launch_id, session_id, created_at_ms)
            .await
    }

    pub(crate) async fn set_launch_published(
        &self,
        launch_id: String,
        session_id: String,
    ) -> dim_agent_runtime::Result<()> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store.set_launch_published(launch_id, session_id).await
    }

    pub(crate) async fn release_launch_key(
        &self,
        launch_id: String,
        reserved_at_ms: i64,
    ) -> dim_agent_runtime::Result<()> {
        let store = self
            .records
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("launchId requires the native store".into()))?;
        store.release_launch_key(launch_id, reserved_at_ms).await
    }

    pub(crate) async fn create_session(
        &self,
        host: &Arc<AgentHost>,
        config: SessionConfig,
        version: u32,
        member: Option<MemberEnvironment>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
    ) -> dim_agent_runtime::Result<Session> {
        let (session, _held) = self
            .create_session_with_launch(
                host,
                config,
                version,
                member,
                origin,
                worktree,
                None,
                Default::default(),
            )
            .await?;
        Ok(session)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the owner signature mirrors the fields the Session is created with"
    )]
    async fn create_session_with_launch(
        &self,
        host: &Arc<AgentHost>,
        config: SessionConfig,
        version: u32,
        member: Option<MemberEnvironment>,
        origin: SessionOrigin,
        worktree: Option<PreparedWorktree>,
        launch: Option<LaunchKeyInput>,
        directories: InitialDirectories,
    ) -> dim_agent_runtime::Result<(Session, SessionUse)> {
        if self.is_draining() {
            return Err(AgentError::Reloading("daemon draining".into()));
        }
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            let mut config = config;
            config.exclude_codemode_below(version);
            let leader = member.as_ref().map(|member| member.leader.as_str());
            match self
                .prepare_session(host, &config, version, leader, origin, worktree, launch)
                .await
            {
                Some((id, options, ownership)) => {
                    let guard = self.directory.register_member_for_creation(
                        &id,
                        config.collaboration_role,
                        member.as_ref(),
                    );
                    if let Some(member) = member.as_ref() {
                        self.seed_member_instructions(&id, &member.leader).await?;
                    }
                    let creation = async {
                        self.seed_directories(&id, directories);
                        run_session_creation(host.clone(), config, options, guard).await
                    };
                    self.admit(host, &id, &host.agent_id, version, creation, ownership)
                        .await
                }
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let guard = self.directory.register_member_for_creation(
                        &id,
                        config.collaboration_role,
                        member.as_ref(),
                    );
                    if let Some(member) = member.as_ref() {
                        self.seed_member_instructions(&id, &member.leader).await?;
                    }
                    let _slot = self.slot(&id);
                    self.seed_directories(&id, directories);
                    let options = CreateSessionOptions::default().id(id);
                    let session =
                        run_session_creation(host.clone(), config, options, guard).await?;
                    self.insert_version(session.id(), &host.agent_id, version);
                    let held = self.acquire(session.id()).await?;
                    Ok((session, held))
                }
            }
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }
    pub(crate) async fn admit(
        &self,
        host: &Arc<AgentHost>,
        id: &str,
        agent_id: &str,
        version: u32,
        creation: impl Future<Output = dim_agent_runtime::Result<Session>>,
        ownership: Option<ProjectOwnership>,
    ) -> dim_agent_runtime::Result<(Session, SessionUse)> {
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            let activity = Arc::new(self.hold_session_use().await?);
            let slot = self.slot(id);
            let gate = slot.gate.lock().await;
            let session = match creation.await {
                Ok(session) => session,
                Err(error) => {
                    drop(gate);
                    drop(slot);
                    drop(ownership);
                    self.directory.inner.lock().expect("agent index").sweep();
                    return Err(error);
                }
            };
            self.insert_version(id, agent_id, version);
            if let Some(ownership) = ownership {
                tokio::spawn(ownership.when_closed(session.closed()));
            }
            slot.uses.fetch_add(1, Ordering::AcqRel);
            slot.acquired.fetch_add(1, Ordering::AcqRel);
            let held = SessionUse {
                host: host.clone(),
                session: session.clone(),
                effective_cwd: session.config().cwd.clone(),
                slot: slot.clone(),
                _activity: activity,
            };
            drop(gate);
            drop(slot);
            Ok((session, held))
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }
    pub(crate) async fn call(
        &self,
        request: crate::agents::sessions::CallRequest,
        row: Option<&tokio_util::sync::CancellationToken>,
    ) -> std::result::Result<Option<serde_json::Value>, RouteError> {
        let id = request.session_id.clone();
        if self.stopping.is_cancelled() {
            return Err(RouteError::SessionReloading(id));
        }
        let used = self.acquire(&id).await.map_err(|error| match error {
            AgentError::Reloading(_) => RouteError::SessionReloading(id.clone()),
            AgentError::Closed(closed) if self.stopping.is_cancelled() => {
                RouteError::SessionReloading(closed)
            }
            AgentError::Closed(_) => RouteError::NoSession(id.clone()),
            error => RouteError::SessionUnavailable {
                session: id.clone(),
                reason: error.to_string(),
            },
        })?;
        let session = &used.session;
        if session.is_closing() {
            return Err(RouteError::SessionClosing(id));
        }
        let writes = request.service == "timelineContext"
            && matches!(request.method.as_str(), "input" | "inputIfHead" | "inputs");
        if writes
            && (self.stopping.is_cancelled()
                || row.is_some_and(tokio_util::sync::CancellationToken::is_cancelled))
        {
            return Err(RouteError::SessionReloading(id));
        }
        let Some(routed) = used.host.agent.routed_session(&id) else {
            return Err(if session.is_closing() {
                RouteError::SessionClosing(id)
            } else {
                RouteError::SessionUnavailable {
                    session: id,
                    reason: "the Session's scope is not provided".into(),
                }
            });
        };
        let scope = routed.scope().clone();
        route_call(&scope, request).await
    }
    pub(crate) async fn delete(&self, id: &str) -> dim_agent_runtime::Result<bool> {
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            dim_agent_runtime::check_session_id(id)?;
            let slot = self.slot(id);
            let gate = slot.gate.lock().await;
            let removed = self.remove_locked(id, &slot).await?;
            let deleted = removed.deleted;
            drop(gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            self.announce(removed).await;
            Ok(deleted)
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }

    pub(crate) fn archived_at_in_memory(&self, id: &str) -> Option<u64> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .archived
            .get(id)
            .copied()
    }

    async fn archive_blocker(&self, id: &str) -> dim_agent_runtime::Result<Option<ArchiveOutcome>> {
        if let Some(reason) = self.in_use_reason(id).await? {
            return Ok(Some(ArchiveOutcome::InUse(reason)));
        }
        let Some(loops) = self.admission_ctx().get::<dim_agent_scheduler::Loops>() else {
            return Ok(None);
        };
        let blocker = match loops.has_live_loop(id).await {
            Ok(false) => return Ok(None),
            Ok(true) => ArchiveOutcome::InUse("a Session loop is active".to_owned()),
            Err(error) => ArchiveOutcome::LoopReadFailed(error.code()),
        };
        let exists = match &self.session_store {
            Some(store) => store.session_config_text(id).await?.is_some(),
            None => self.session(id).is_some(),
        };
        Ok(Some(if exists {
            blocker
        } else {
            ArchiveOutcome::NotFound
        }))
    }

    pub(crate) async fn archive_session(
        &self,
        id: &str,
        require_inactive: bool,
    ) -> dim_agent_runtime::Result<ArchiveOutcome> {
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            dim_agent_runtime::check_session_id(id)?;
            let slot = self.slot(id);
            let gate = slot.gate.lock().await;
            let outcome = if require_inactive
                && let Some(blocker) = self.archive_blocker(id).await?
            {
                blocker
            } else {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                if let Some(store) = &self.session_store {
                    match crate::storage::archive_session(store, id, now_ms).await? {
                        crate::storage::ArchiveStoreOutcome::Archived {
                            archived_at,
                            changed,
                        } => ArchiveOutcome::Archived {
                            archived_at,
                            changed,
                        },
                        crate::storage::ArchiveStoreOutcome::NotFound => ArchiveOutcome::NotFound,
                        crate::storage::ArchiveStoreOutcome::MemberRefused => {
                            ArchiveOutcome::MemberRefused
                        }
                    }
                } else {
                    match self.session(id) {
                        Some((_, session))
                            if session.config().collaboration_role == CollaborationRole::Member =>
                        {
                            ArchiveOutcome::MemberRefused
                        }
                        Some(_) => {
                            let mut inner = self.directory.inner.lock().expect("agent index");
                            if let Some(&existing) = inner.archived.get(id) {
                                ArchiveOutcome::Archived {
                                    archived_at: existing,
                                    changed: false,
                                }
                            } else {
                                inner.archived.insert(id.to_owned(), now_ms);
                                ArchiveOutcome::Archived {
                                    archived_at: now_ms,
                                    changed: true,
                                }
                            }
                        }
                        None => ArchiveOutcome::NotFound,
                    }
                }
            };
            drop(gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            Ok(outcome)
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }

    pub(crate) async fn unarchive_session(
        &self,
        id: &str,
    ) -> dim_agent_runtime::Result<UnarchiveOutcome> {
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            dim_agent_runtime::check_session_id(id)?;
            let slot = self.slot(id);
            let gate = slot.gate.lock().await;
            let outcome = if let Some(store) = &self.session_store {
                match crate::storage::unarchive_session(store, id).await? {
                    crate::storage::UnarchiveStoreOutcome::Unarchived { changed } => {
                        UnarchiveOutcome::Unarchived { changed }
                    }
                    crate::storage::UnarchiveStoreOutcome::NotFound => UnarchiveOutcome::NotFound,
                    crate::storage::UnarchiveStoreOutcome::MemberRefused => {
                        UnarchiveOutcome::MemberRefused
                    }
                }
            } else {
                match self.session(id) {
                    Some((_, session))
                        if session.config().collaboration_role == CollaborationRole::Member =>
                    {
                        UnarchiveOutcome::MemberRefused
                    }
                    Some(_) => {
                        let changed = self
                            .directory
                            .inner
                            .lock()
                            .expect("agent index")
                            .archived
                            .remove(id)
                            .is_some();
                        UnarchiveOutcome::Unarchived { changed }
                    }
                    None => UnarchiveOutcome::NotFound,
                }
            };
            drop(gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            Ok(outcome)
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }

    pub(crate) async fn delete_if_inactive(
        &self,
        id: &str,
    ) -> dim_agent_runtime::Result<DeleteOutcome> {
        dim_agent_runtime::check_session_id(id)?;
        let slot = self.slot(id);
        let gate = slot.gate.lock().await;
        let (outcome, removed) = match self.in_use_reason(id).await? {
            Some(reason) => (DeleteOutcome::InUse(reason), None),
            None => {
                let removed = self.remove_locked(id, &slot).await?;
                (DeleteOutcome::Removed(removed.deleted), Some(removed))
            }
        };
        drop(gate);
        drop(slot);
        self.directory.inner.lock().expect("agent index").sweep();
        if let Some(removed) = removed {
            self.announce(removed).await;
        }
        Ok(outcome)
    }

    pub(crate) async fn rollback(&self, id: &str) -> dim_agent_runtime::Result<()> {
        ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
            dim_agent_runtime::check_session_id(id)?;
            let slot = self.slot(id);
            let gate = slot.gate.lock().await;
            let loaded = self
                .host_by_session(id)
                .and_then(|host| host.agent.get_session(id));
            if let Some(session) = loaded {
                slot.closed.store(true, Ordering::Release);
                if let Err(error) = session.close().await {
                    tracing::error!(
                        %error,
                        session_id = id,
                        "Session cleanup failed before its rollback"
                    );
                }
            }
            self.release_session_temp(id).await;
            self.directory.settle(id, None);
            self.directory.forget_member(id);
            if let Some(store) = &self.session_store {
                use dim_agent_runtime::TimelineStore;
                store.timeline_store().rollback_session(id).await?;
            }
            let owner = {
                let mut inner = self.directory.inner.lock().expect("agent index");
                let owner = inner.versions.remove(id);
                inner.archived.remove(id);
                inner.unavailable_sessions.remove(id);
                slot.deleted.store(true, Ordering::Release);
                owner
            };
            if let Some((agent_id, _)) = &owner {
                let agent_id = agent_id.clone();
                self.release_owned(&agent_id).await;
            }
            drop(gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            Ok(())
        })
        .await
        .map_err(|_| AgentError::Reloading("process admission".into()))?
    }

    async fn remove_locked(
        &self,
        id: &str,
        slot: &Arc<SessionSlot>,
    ) -> dim_agent_runtime::Result<Removed> {
        if let Some(records) = &self.records {
            for member in records.led_members(id).await? {
                Box::pin(self.delete(&member)).await?;
            }
            for agent_id in records.owned_agents(id).await? {
                let _ = self.close(&agent_id).await;
                records.delete(&agent_id).await?;
            }
        }
        let loaded = self
            .host_by_session(id)
            .and_then(|host| host.agent.get_session(id));
        let had_loaded = loaded.is_some();
        if let Some(session) = loaded {
            slot.closed.store(true, Ordering::Release);
            if let Err(error) = session.close().await {
                tracing::error!(%error, session_id = id, "Session cleanup failed before its delete");
            }
        }
        self.release_session_temp(id).await;
        self.directory.settle(id, None);
        let unloaded = !had_loaded && !slot.closed.load(Ordering::Acquire);
        let recorded_owner = match &self.session_store {
            Some(store) => store.owner(id).await?,
            None => None,
        };
        let stored = match &self.session_store {
            Some(store) => store.delete_session(id).await?,
            None => false,
        };
        let deleted = stored || (self.session_store.is_none() && had_loaded);
        self.directory.forget_member(id);
        for member in self.directory.members_of(id) {
            self.directory.forget_member(&member);
        }
        let owner = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let owner = inner.versions.remove(id);
            inner.unavailable_sessions.remove(id);
            if stored || slot.closed.load(Ordering::Acquire) {
                slot.closed.store(true, Ordering::Release);
                slot.deleted.store(true, Ordering::Release);
            }
            owner
        };
        if let Some((agent_id, _)) = &owner {
            let agent_id = agent_id.clone();
            self.release_owned(&agent_id).await;
        }
        let mut notices = Vec::new();
        if let Some((agent_id, _)) = owner.clone().filter(|_| unloaded && stored) {
            notices.push(DeletedNotice::Unloaded(UnloadedSessionDeleted {
                agent_id,
                session_id: id.to_owned(),
            }));
        }
        if deleted {
            let agent_id = owner
                .map(|(agent_id, _)| agent_id)
                .or(recorded_owner)
                .unwrap_or_default();
            notices.push(DeletedNotice::Session(SessionDeleted {
                agent_id,
                session_id: id.to_owned(),
            }));
        }
        Ok(Removed { deleted, notices })
    }

    async fn announce(&self, removed: Removed) {
        let (_, root) = self
            .loader
            .get()
            .expect("AgentsPlugin apply sets the loader");
        for notice in removed.notices {
            let (name, error) = match notice {
                DeletedNotice::Unloaded(notice) => (
                    "an unloaded Session",
                    root.parallel(Arc::new(notice)).await.err(),
                ),
                DeletedNotice::Session(notice) => (
                    "a Session delete",
                    root.parallel(Arc::new(notice)).await.err(),
                ),
            };
            if let Some(error) = error {
                tracing::warn!(%error, "Deletion was not announced: {name}");
            }
        }
    }
    async fn in_use_reason(&self, id: &str) -> dim_agent_runtime::Result<Option<String>> {
        let mut reasons = Vec::new();
        let uses = self.directory.inner.lock().expect("agent index").uses(id);
        if uses > 0 {
            reasons.push(match uses {
                1 => "1 request or subscription is using it".to_owned(),
                uses => format!("{uses} requests or subscriptions are using it"),
            });
        }
        if let Some((_, session)) = self.session(id) {
            match session.in_use() {
                Some(InUse::Held) => reasons.push("a background task holds it".to_owned()),
                Some(InUse::Running) => reasons.push("a turn is running".to_owned()),
                None => {}
            }
        }
        if !reasons.is_empty() {
            return Ok(Some(reasons.join(", ")));
        }
        if let Some(records) = &self.records {
            for member in records.led_members(id).await? {
                if let Some(reason) = Box::pin(self.in_use_reason(&member)).await? {
                    return Ok(Some(format!("its member {member} is in use: {reason}")));
                }
            }
        }
        Ok(None)
    }
    pub(crate) async fn has_members(&self, agent_id: &str) -> bool {
        if self
            .host(Some(agent_id))
            .is_some_and(|host| !host.agent.sessions().is_empty())
        {
            return true;
        }
        match &self.records {
            Some(records) => records
                .member_sessions(agent_id)
                .await
                .map(|members| !members.is_empty())
                .unwrap_or(false),
            None => false,
        }
    }
    pub(crate) async fn release_owned(&self, agent_id: &str) {
        let owned = self.owner(agent_id).is_some_and(|owner| owner.is_some())
            || match &self.records {
                Some(records) => matches!(records.agent_owner(agent_id).await, Ok(Some(_))),
                None => false,
            };
        if !owned {
            return;
        }
        match &self.records {
            Some(records) => {
                if records
                    .member_sessions(agent_id)
                    .await
                    .map(|members| !members.is_empty())
                    .unwrap_or(true)
                {
                    return;
                }
                let _ = self.close(agent_id).await;
                if let Err(error) = records.delete(agent_id).await {
                    tracing::warn!(%error, agent_id, "Owned Agent record was not deleted");
                }
            }
            None if !self.has_open_sessions(agent_id) => {
                let _ = self.close(agent_id).await;
            }
            None => {}
        }
    }
    fn has_open_sessions(&self, agent_id: &str) -> bool {
        self.host(Some(agent_id)).is_some_and(|host| {
            host.agent
                .sessions()
                .iter()
                .any(|session| !session.is_closing())
        })
    }
    async fn remove_unfinished(&self, records: &SessionStore) {
        let unfinished = match records.unfinished_owned().await {
            Ok(unfinished) => unfinished,
            Err(error) => {
                tracing::error!(%error, "Unfinished delegations could not be read");
                return;
            }
        };
        for agent_id in unfinished.incomplete {
            if let Err(error) = records.delete(&agent_id).await {
                tracing::error!(%error, %agent_id, "Incomplete delegation was not removed");
            }
        }
        for agent_id in unfinished.orphaned {
            let members = records.member_sessions(&agent_id).await.unwrap_or_default();
            if let Some(store) = &self.session_store {
                for member in members {
                    if let Err(error) = store.delete_session(&member).await {
                        tracing::error!(%error, session_id = %member, "Orphaned member Session was not removed");
                    }
                }
            }
            if let Err(error) = records.delete(&agent_id).await {
                tracing::error!(%error, %agent_id, "Orphaned owned Agent was not removed");
            }
        }
    }
    pub(crate) async fn resolve_fork_point(
        &self,
        source: &str,
        branch_id: &str,
        anchor: Option<&crate::protocol::ForkAnchor>,
    ) -> Result<u64, RpcError> {
        let usage = self
            .acquire_checked(source, None)
            .await
            .map_err(AcquireSessionError::into_rpc_error)?;
        if usage.session.config().collaboration_role == CollaborationRole::Member {
            return Err(
                AgentError::InvalidInput("a member conversation cannot be forked".into()).into(),
            );
        }
        let target = fork::fork_branch(&usage.session, branch_id, None)
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        let line = usage.session.ensure_line(&target).await?;
        let tree = usage
            .session
            .session_service::<dim_agent_capabilities::timeline_tree::TimelineTree>()?;
        let through = line.sequence();
        let at = match anchor {
            Some(anchor) => fork::message_cut(&line, &tree, through, anchor).await?,
            None => through,
        };
        fork::validate_cut(&line, at).await?;
        if usage.session.is_closing() {
            return Err(AgentError::Closed(source.into()).into());
        }
        Ok(at)
    }

    pub(crate) async fn fork(
        &self,
        params: crate::protocol::Fork,
        server: &ServerConfig,
        closed: CancellationToken,
        scope: Option<(&crate::provider::ProviderService, &str)>,
    ) -> Result<(Session, Option<u64>), RpcError> {
        let source = params.session_id.as_str();
        let at = params.at;
        let append_system_prompt = params.append_system_prompt;
        if self.is_draining() {
            return Err(RpcError::app(
                -32000,
                "daemon_draining",
                "Server is draining for shutdown",
            ));
        }
        let store = self
            .session_store
            .clone()
            .ok_or_else(|| AgentError::InvalidInput("a fork needs the native store".into()))?;
        let usage = self
            .acquire_checked(source, None)
            .await
            .map_err(AcquireSessionError::into_rpc_error)?;
        let session = &usage.session;
        if session.config().collaboration_role == CollaborationRole::Member {
            return Err(
                AgentError::InvalidInput("a member conversation cannot be forked".into()).into(),
            );
        }
        let with_prompt = append_system_prompt.is_some();
        if with_prompt && usage.host.is_external() {
            return Err(RpcError::invalid(
                "External agents cannot take fork instructions",
            ));
        }
        if let Some(driver) = usage.host.driver()
            && !driver.prior_history
        {
            return Err(RpcError::app(
                -32000,
                "unsupported",
                format!(
                    "External agent driver `{}` does not support forking with prior history",
                    driver.driver_id
                ),
            ));
        }
        let target = fork::fork_branch(
            session,
            params.branch_id.as_deref().unwrap_or(ROOT_BRANCH_ID),
            Some(at),
        )
        .map_err(|error| RpcError::invalid(error.to_string()))?;
        let branch = session.ensure_line(&target).await?;
        let tree =
            session.session_service::<dim_agent_capabilities::timeline_tree::TimelineTree>()?;
        let prepared: std::result::Result<u64, AgentError> = async {
            let at = fork::cut_before_attachment_companion(&tree, &target, at).await?;
            fork::validate_cut(&branch, at).await?;
            Ok(at)
        }
        .await;
        if session.is_closing() {
            return Err(AgentError::Closed(source.into()).into());
        }
        let at = prepared?;
        let chain = if target == ROOT_BRANCH_ID {
            None
        } else {
            Some(fork::branch_chain(&tree.directory(), &target, at)?)
        };
        let creation_below = chain.as_ref().map_or(at, |segments| {
            segments.first().map_or(at, |(_, through)| *through)
        });
        let root = match &chain {
            Some(_) => Some(self.line(source, ROOT_BRANCH_ID)?),
            None => None,
        };
        let mut missing =
            fork::missing_creation(root.as_ref().unwrap_or(&branch), creation_below).await?;
        let facts = match &chain {
            Some(segments) => {
                let mut consumed = BTreeSet::new();
                for (branch, through) in segments {
                    consumed.extend(fork::consumed_inputs(&tree, branch, *through).await?);
                }
                let mut facts = crate::storage::fork_chain::ForkFacts::default();
                for (branch, through) in &segments[..segments.len() - 1] {
                    facts
                        .unfinished_execs
                        .extend(fork::unfinished_execs(&tree, branch, *through, &consumed).await?);
                }
                facts.consumed_inputs = consumed;
                let root = root.as_ref().expect("branch forks hold the root line");
                facts.host_updates =
                    fork::host_updates(&tree, &target, root, at, segments[0].1).await?;
                if !facts.host_updates.is_empty() {
                    facts.missing_creation = missing.take().map(|(_, event)| event);
                }
                facts
            }
            None => crate::storage::fork_chain::ForkFacts::default(),
        };
        let version = self
            .version_of(source)
            .ok_or_else(|| AgentError::Closed(source.into()))?;
        let stored = store
            .session_config_text(source)
            .await?
            .ok_or_else(|| AgentError::Closed(source.to_owned()))?;
        let mut config = serde_json::from_str::<SessionConfig>(&stored)
            .map_err(|error| AgentError::Storage(format!("the source configuration: {error}")))?;
        if let Some(expected) = params.expected_config.as_ref() {
            let line = crate::protocol::BranchCursor {
                branch_id: target.clone(),
                sequence: at,
            };
            check_configuration(session, &config, &line, expected, RpcError::from).await?;
        }
        if !usage.host.is_external()
            && let Some((provider, scope)) = scope
        {
            let adopted = tree
                .adopted_configuration(target, Some(at))
                .await?
                .configuration;
            let (provider_id, metadata) = match &adopted {
                Some(adopted) => (&adopted.provider_id, adopted.metadata.as_ref()),
                None => (&config.model.provider_id, config.model.metadata.as_ref()),
            };
            provider.check_fork_route(scope, provider_id, metadata)?;
        }
        config.exclude_codemode_below(version);
        let destination = match params.cwd {
            Some(cwd) if cwd != config.cwd => {
                let resolved = server.local_session_cwd(&cwd).await?;
                (resolved != config.cwd).then_some(resolved)
            }
            _ => None,
        };
        let mut record = stored;
        if config.initial_title.take().is_some() || destination.is_some() {
            let mut value: serde_json::Value = serde_json::from_str(&record).map_err(|error| {
                AgentError::Storage(format!("the source configuration: {error}"))
            })?;
            let Some(members) = value.as_object_mut() else {
                return Err(AgentError::Storage(
                    "the source configuration is not an object".into(),
                )
                .into());
            };
            members.remove(INITIAL_TITLE);
            if let Some(cwd) = &destination {
                let nonlocal = || RpcError::invalid("Changing cwd requires a local-only Session");
                if !config.on_demand_envs.is_empty() {
                    return Err(nonlocal());
                }
                if let Some(env) = &mut config.environments {
                    if env.default_env != "local" || env.envs.len() != 1 {
                        return Err(nonlocal());
                    }
                    let local = env.envs.get_mut("local").ok_or_else(nonlocal)?;
                    local.cwd.clone_from(cwd);
                    value["environments"]["envs"]["local"]["cwd"] = cwd.clone().into();
                }
                self.check_local_cwd(Path::new(cwd))?;
                config.cwd.clone_from(cwd);
                value["cwd"] = cwd.clone().into();
            }
            record = serde_json::to_string(&value)
                .map_err(|error| AgentError::Storage(format!("the fork configuration: {error}")))?;
        }
        let source = params.session_id;
        let publisher = store.clone();
        let directories = self
            .initial_directories(
                &usage.host,
                &config,
                (params.additional_directories, closed),
            )
            .await?;
        let unpublished = destination.is_some() || with_prompt || !directories.roots.is_empty();
        let (id, options, ownership) = self.prepared(
            local_project_cwd(&config),
            &usage.host.agent_id,
            move |fork| {
                Box::pin(async move {
                    use crate::storage::fork_chain::ForkPoint;
                    let point = match &chain {
                        Some(segments) => ForkPoint::Branch(segments, &facts),
                        None => ForkPoint::Root(at),
                    };
                    store
                        .copy_fork(&source, &fork, point, &record, unpublished)
                        .await
                })
            },
        );
        let mut sequence = None;
        let creation = async {
            self.seed_directories(&id, directories);
            let fork = usage.host.agent.create_session(config, options).await?;
            let initialize = async {
                if let Some((boundary, _)) = missing {
                    boundary.record(&fork).await?;
                }
                if let Some(text) = append_system_prompt {
                    use dim_agent_capabilities::host_config;
                    #[cfg(feature = "testing")]
                    {
                        let hold = self.fork_prompt_hold.lock().unwrap().take();
                        if let Some(hold) = hold {
                            hold.mark_entered();
                            hold.wait_released().await;
                        }
                    }
                    let invalid =
                        || AgentError::InvalidInput("Cannot apply fork instructions".into());
                    let current = host_config::get(&fork).map_err(|_| invalid())?;
                    let expected_version = current.version;
                    let patch = host_config::Patch {
                        append_system_prompt: Some(text),
                        ..Default::default()
                    };
                    host_config::update(&fork, current, expected_version, patch)
                        .await
                        .map_err(|_| invalid())?;
                }
                if let Some(cwd) = &destination
                    && server.local_session_cwd(cwd).await.as_ref().ok() != Some(cwd)
                {
                    return Err(AgentError::InvalidInput(
                        "Fork destination changed during setup".into(),
                    ));
                }
                if destination.is_some() {
                    sequence = Some(fork.line(ROOT_BRANCH_ID)?.sequence());
                }
                if unpublished {
                    publisher
                        .publish_fork(&id, &usage.host.agent_id, version)
                        .await?;
                }
                Ok(())
            };
            if let Err(error) = initialize.await {
                use dim_agent_runtime::TimelineStore;
                if let Err(close) = fork.close().await {
                    tracing::error!(%close, session_id = %id, "Fork cleanup failed");
                }
                publisher.timeline_store().rollback_session(&id).await?;
                return Err(error);
            }
            Ok(fork)
        };
        let (fork, _held) = self
            .admit(
                &usage.host,
                &id,
                &usage.host.agent_id,
                version,
                creation,
                ownership,
            )
            .await
            .map_err(|error| match error {
                AgentError::InvalidInput(message) if with_prompt || destination.is_some() => {
                    RpcError::invalid(message)
                }
                other => other.into(),
            })?;
        let restored = self
            .ctx
            .get()
            .expect("AgentsPlugin apply sets its context")
            .parallel(SessionRestored {
                agent_id: usage.host.agent_id.clone(),
                session_id: id,
            })
            .await;
        if let Err(error) = restored {
            if destination.is_some() {
                tracing::error!(
                    %error,
                    session_id = %fork.id(),
                    "Fork restore notification failed"
                );
            } else {
                return Err(AgentError::from(error).into());
            }
        }
        Ok((fork, sequence))
    }
    pub(crate) async fn create(
        &self,
        id: uuid::Uuid,
        profile: Option<AgentProfile>,
        owner: Option<&str>,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        let profile = match profile {
            Some(profile) => {
                self.check_profile(&profile)
                    .map_err(|error| AgentOpError::Build(AgentError::Build(error)))?;
                profile
            }
            None => process_default(&self.session_defaults),
        };
        self.load(id.to_string(), false, profile, owner.map(str::to_owned))
            .await
    }
    pub fn check_profile(&self, profile: &AgentProfile) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for tool in profile.tools.iter().flatten() {
            if !seen.insert(tool) {
                return Err(format!("tool {tool} is listed twice"));
            }
        }
        if let Some(skills) = &profile.skills {
            validate_skill_names(skills)?;
        }
        Ok(())
    }
    async fn close_entry(&self, entry: Entry) -> Result<(), AgentOpError> {
        let key = (entry.host.agent_id.clone(), entry.host.driver_generation());
        let own_sessions: HashSet<String> = entry
            .host
            .agent
            .sessions()
            .into_iter()
            .map(|session| session.id().to_owned())
            .collect();
        let closed = entry.host.agent.close().await;
        let unloaded = entry.view.shutdown().await;
        {
            let mut inner = self.directory.inner.lock().expect("agent index");
            inner.instances.remove(&key);
            inner.closing.remove(&key);
        }
        self.directory
            .settle_agent_sessions(&key.0, Some(&own_sessions));
        unloaded.map_err(AgentOpError::Unload)?;
        closed.map_err(AgentOpError::Settle)
    }
    pub async fn close(&self, agent_id: &str) -> Result<(), AgentOpError> {
        let _guard = self.agent_ops.lock().await;
        let entry = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let Some(entry) = inner.agents.remove(agent_id) else {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            };
            let key = (agent_id.to_owned(), entry.host.driver_generation());
            inner.closing.insert(key, entry.host.clone());
            entry
        };
        self.close_entry(entry).await
    }
    pub async fn settle_all(&self) -> Vec<AgentError> {
        self.stopping.cancel();
        let mut errors = vec![];
        let mut tasks = tokio::task::JoinSet::new();
        for host in self.hosts() {
            let agent = host.agent.clone();
            tasks.spawn(async move { agent.close().await });
        }
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(Err(error)) => errors.push(error),
                Err(error) => errors.push(AgentError::fault(
                    "close",
                    format!("agent close task failed: {error}"),
                )),
                Ok(Ok(())) => {}
            }
        }
        errors
    }

    pub(crate) fn begin_external_starting(&self, agent_id: &str, generation: u64) {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .external_starting
            .insert((agent_id.to_owned(), generation));
    }

    pub(crate) async fn register_external(
        &self,
        binding: crate::agents::external_agents::ExternalDriverBinding,
        driver: dim_agent_capabilities::agent_loop::external_agent::DescribeReply,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        let agent_id = crate::agents::external_agents::external_agent_id(&binding.driver_id);
        let generation = binding.generation;
        let mut builder = self.builder.clone();
        for part in crate::agents::external_agents::EXTERNAL_EXCLUDED_PARTS {
            builder.exclude_part(*part);
        }
        builder
            .require_part(crate::agents::external_agents::EXTERNAL_PROXY_BRANCH_PART)
            .session_private_value(
                crate::agents::external_agents::EXTERNAL_DRIVER_BINDING_KEY,
                Arc::new(binding),
            );
        let profile = AgentProfile {
            name: driver.display_name.clone(),
            description: driver.description.clone(),
            system_prompt: String::new(),
            tools: None,
            skills: None,
            model: None,
        };
        self.load_with(
            builder,
            agent_id,
            false,
            profile,
            None,
            HostExecution::External(ExternalHost { driver, generation }),
        )
        .await
    }

    pub(crate) fn retire_external_generation(&self, agent_id: &str, generation: u64) {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .mark_external_retired(agent_id, generation);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_external_publish(&self) -> Arc<crate::UnregisteredRemovalHold> {
        let hold = Arc::new(crate::UnregisteredRemovalHold::default());
        *self.external_publish_hold.lock().expect("publish hold") = Some(hold.clone());
        hold
    }

    #[cfg(feature = "testing")]
    async fn wait_external_publish_hold(&self) {
        let hold = self
            .external_publish_hold
            .lock()
            .expect("publish hold")
            .take();
        if let Some(hold) = hold {
            let release = hold.release.notified();
            tokio::pin!(release);
            release.as_mut().enable();
            hold.reached.notify_waiters();
            release.await;
        }
    }

    pub(crate) async fn unregister_external(
        &self,
        agent_id: &str,
        generation: u64,
    ) -> Result<(), AgentOpError> {
        let entry = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            inner.mark_external_retired(agent_id, generation);
            let matches = inner
                .agents
                .get(agent_id)
                .is_some_and(|entry| entry.host.driver_generation() == Some(generation));
            if !matches {
                return Ok(());
            }
            let entry = inner.agents.remove(agent_id).expect("checked present");
            inner
                .closing
                .insert((agent_id.to_owned(), Some(generation)), entry.host.clone());
            entry
        };
        self.close_entry(entry).await
    }

    async fn load(
        &self,
        agent_id: String,
        default: bool,
        profile: AgentProfile,
        owner: Option<String>,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        self.load_with(
            self.builder.clone(),
            agent_id,
            default,
            profile,
            owner,
            HostExecution::Native,
        )
        .await
    }

    async fn load_with(
        &self,
        builder: AgentBuilder,
        agent_id: String,
        default: bool,
        profile: AgentProfile,
        owner: Option<String>,
        execution: HostExecution,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        let driver_generation = match &execution {
            HostExecution::Native => None,
            HostExecution::External(external) => Some(external.generation),
        };
        let (loader, root) = self
            .loader
            .get()
            .expect("AgentsPlugin apply sets the loader");
        let root = root.clone();
        let spec = AgentSpec {
            builder,
            agent_id: agent_id.clone(),
            default,
            profile: Arc::new(std::sync::RwLock::new(profile)),
            owner,
            execution,
        };
        let deadline = tokio::time::Instant::now() + self.startup_timeout;
        let timed_out = || AgentError::Build(format!("agent {agent_id} initialization timed out"));
        let creating_loader = loader.clone();
        let activity = self.activity.clone();
        let admission_ctx = self.admission_ctx().clone();
        let (admitted_tx, admitted_rx) = tokio::sync::oneshot::channel::<()>();
        let (created_tx, created_rx) =
            tokio::sync::oneshot::channel::<Result<Instance, AgentOpError>>();
        let finish = CancellationToken::new();
        let finish_wait = finish.clone();
        let finish_guard = finish.drop_guard();
        let creation_task = tokio::spawn(async move {
            let _ = ProcessActivity::keep_typed(&activity, &admission_ctx, move || async move {
                let _ = admitted_tx.send(());
                #[cfg(test)]
                tests::creation_held(&spec.agent_id, &root).await;
                let created = creating_loader
                    .create_instance(&root, AGENT_GROUP)
                    .with(spec)
                    .await
                    .map_err(|error| AgentOpError::Build(AgentError::Build(error.to_string())));
                match created {
                    Ok(instance) => {
                        if let Err(Ok(late)) = created_tx.send(Ok(instance)) {
                            let _ = late.view.shutdown().await;
                        } else {
                            finish_wait.cancelled().await;
                        }
                    }
                    Err(error) => {
                        let _ = created_tx.send(Err(error));
                    }
                }
            })
            .await;
        });
        if admitted_rx.await.is_err() {
            drop(finish_guard);
            let _ = creation_task.await;
            return Err(AgentError::Reloading("process admission".into()).into());
        }
        let key = (agent_id.clone(), driver_generation);
        let instance = match tokio::time::timeout_at(deadline, created_rx).await {
            Ok(Ok(Ok(instance))) => instance,
            Ok(Ok(Err(error))) => {
                self.directory.forget_key(&agent_id, driver_generation);
                drop(finish_guard);
                let _ = creation_task.await;
                return Err(error);
            }
            Ok(Err(_)) => {
                self.directory.forget_key(&agent_id, driver_generation);
                drop(finish_guard);
                let _ = creation_task.await;
                return Err(AgentOpError::Build(AgentError::fault(
                    "agent creation",
                    "agent creation task ended before reporting an instance",
                )));
            }
            Err(_) => {
                self.directory.forget_key(&agent_id, driver_generation);
                return Err(timed_out().into());
            }
        };
        let ready = tokio::time::timeout_at(
            deadline,
            wait_for_agent_rows(loader, &instance, &self.stopping),
        )
        .await
        .unwrap_or_else(|_| Err(timed_out()));
        let view = instance.view;
        let host = ready.and_then(|()| {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let host = inner
                .pending
                .remove(&key)
                .ok_or_else(|| AgentError::Build(format!("agent {agent_id} did not register")))?;
            inner.instances.insert(key.clone(), view.clone());
            Ok(host)
        });
        let host = match host {
            Ok(host) => host,
            Err(error) => {
                self.directory.forget_key(&agent_id, driver_generation);
                let _ = view.shutdown().await;
                drop(finish_guard);
                let _ = creation_task.await;
                return Err(error.into());
            }
        };
        if let Some(generation) = driver_generation {
            let stale_entry = {
                let mut inner = self.directory.inner.lock().expect("agent index");
                if !inner.can_publish_external(&agent_id, generation) {
                    inner.closing.insert(key.clone(), host.clone());
                    Some(Entry {
                        host: host.clone(),
                        view: view.clone(),
                    })
                } else {
                    None
                }
            };
            if let Some(entry) = stale_entry {
                let _ = self.close_entry(entry).await;
                drop(finish_guard);
                let _ = creation_task.await;
                return Err(AgentOpError::Build(AgentError::Cancelled(format!(
                    "external agent {agent_id} generation {generation} superseded"
                ))));
            }
        }
        if let Some(records) = &self.records
            && let Err(error) = records
                .save(&agent_id, &host.profile(), default, host.owner.as_deref())
                .await
        {
            self.directory.forget_key(&agent_id, driver_generation);
            let settled = host.agent.close().await;
            let unloaded = view.shutdown().await;
            self.directory
                .inner
                .lock()
                .expect("agent index")
                .instances
                .remove(&key);
            drop(finish_guard);
            let _ = creation_task.await;
            return Err(AgentOpError::Build(
                AgentError::aggregate(
                    std::iter::once(error)
                        .chain(settled.err())
                        .chain(unloaded.err().map(AgentError::from))
                        .collect(),
                )
                .expect_err("Agent record write failed"),
            ));
        }
        #[cfg(feature = "testing")]
        if driver_generation.is_some() {
            self.wait_external_publish_hold().await;
        }
        let publication = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            if let Some(generation) = driver_generation {
                if !inner.can_publish_external(&agent_id, generation) {
                    inner.closing.insert(key, host.clone());
                    Err((generation, Entry { host, view }))
                } else {
                    inner.mark_external_published(&agent_id, generation);
                    let previous = inner.agents.insert(
                        agent_id.clone(),
                        Entry {
                            host: host.clone(),
                            view,
                        },
                    );
                    if let Some(prev) = &previous {
                        inner.closing.insert(
                            (prev.host.agent_id.clone(), prev.host.driver_generation()),
                            prev.host.clone(),
                        );
                    }
                    Ok((host, previous))
                }
            } else {
                let previous = inner.agents.insert(
                    agent_id.clone(),
                    Entry {
                        host: host.clone(),
                        view,
                    },
                );
                if let Some(prev) = &previous {
                    inner.closing.insert(
                        (prev.host.agent_id.clone(), prev.host.driver_generation()),
                        prev.host.clone(),
                    );
                }
                Ok((host, previous))
            }
        };
        let (host, replaced) = match publication {
            Ok(published) => published,
            Err((generation, stale_entry)) => {
                let _ = self.close_entry(stale_entry).await;
                drop(finish_guard);
                let _ = creation_task.await;
                return Err(AgentOpError::Build(AgentError::Cancelled(format!(
                    "external agent {agent_id} generation {generation} superseded"
                ))));
            }
        };
        if let Some(previous) = replaced {
            let _ = self.close_entry(previous).await;
        }
        drop(finish_guard);
        let _ = creation_task.await;
        Ok(host)
    }
}

type StoredKeys = Key<SessionStore>;

pub(crate) struct AgentsPlugin {
    builder: AgentBuilder,
    config: Arc<ServerConfig>,
    root: Ctx,
    stored: Option<StoredKeys>,
    settings: Option<Key<Settings>>,
    host_platform: Option<Key<dim_agent_capabilities::host_platform::HostPlatform>>,
    loader: Key<Loader>,
    directory: Key<AgentDirectory>,
    activity: Key<ProcessActivity>,
    parts: Key<dim_agent_runtime::PartRegistry>,
    #[cfg(feature = "testing")]
    probe: Option<Arc<crate::AssemblyProbe>>,
}
impl AgentsPlugin {
    pub fn new(
        names: &Names<'_>,
        builder: AgentBuilder,
        config: Arc<ServerConfig>,
        root: Ctx,
    ) -> rutis::Result<Self> {
        Ok(Self {
            stored: config
                .database_path
                .is_some()
                .then(|| names.key())
                .transpose()?,
            settings: config
                .local_execution()
                .then(|| names.key::<Settings>())
                .transpose()?,
            host_platform: config
                .local_execution()
                .then(|| names.key::<dim_agent_capabilities::host_platform::HostPlatform>())
                .transpose()?,
            loader: names.key()?,
            directory: Key::of(),
            activity: names.key()?,
            parts: names.key()?,
            builder,
            #[cfg(feature = "testing")]
            probe: config.assembly_probe.clone(),
            config,
            root,
        })
    }
}
impl DynPlugin for AgentsPlugin {
    fn name(&self) -> &str {
        "Agents"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut injects = Vec::new();
        if let Some(store) = &self.stored {
            injects.push(store.erase());
        }
        if let Some(settings) = &self.settings {
            injects.push(settings.erase());
        }
        if let Some(host_platform) = &self.host_platform {
            injects.push(host_platform.erase());
        }
        injects.push(self.loader.erase());
        injects.push(self.directory.erase());
        injects.push(self.activity.erase());
        injects.push(self.parts.erase());
        injects
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let stored = match &self.stored {
                Some(store) => Some(ctx.require_at(store)?),
                None => None,
            };
            let settings = match &self.settings {
                Some(settings) => Some(ctx.require_at(settings)?),
                None => None,
            };
            let host_platform = match &self.host_platform {
                Some(host_platform) => Some(ctx.require_at(host_platform)?),
                None => None,
            };
            let loader = ctx.require_at(&self.loader)?;
            let directory = ctx.require_at(&self.directory)?;
            directory.set_settings(settings.as_ref());
            let parts = ctx.require_at(&self.parts)?;
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "AgentsSession",
                |mount| {
                    Ok(Some(
                        Box::new(configuration::AgentsSessionPlugin::new(mount.names)?)
                            as Box<dyn DynPlugin>,
                    ))
                },
            )?;
            let with_store = self.stored.is_some();
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "SessionLanguage",
                move |mount| {
                    Ok(Some(
                        Box::new(crate::agents::session_language::SessionLanguagePlugin::new(
                            mount.names,
                            with_store,
                        )?) as Box<dyn DynPlugin>,
                    ))
                },
            )?;
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "SessionToolMode",
                move |mount| {
                    Ok(Some(Box::new(
                        crate::agents::session_tool_mode::SessionToolModePlugin::new(
                            mount.names,
                            with_store,
                        )?,
                    ) as Box<dyn DynPlugin>))
                },
            )?;
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "SessionEnvironments",
                move |mount| {
                    Ok(Some(
                        Box::new(crate::environment::session::SessionEnvironmentsPlugin::new(
                            mount.names,
                            with_store,
                        )?) as Box<dyn DynPlugin>,
                    ))
                },
            )?;
            let mut builder = self.builder.clone();
            builder.exclude_part(crate::agents::external_agents::EXTERNAL_PROXY_BRANCH_PART);
            let (records, session_store) = match stored {
                Some(store) => {
                    directory.persisted.store(true, Ordering::Release);
                    builder.timeline_store(store.timeline_store());
                    (Some(store.clone()), Some(store))
                }
                None => (None, None),
            };
            if let Some(records) = &records {
                for (member, leader) in records.members().await? {
                    directory.record_local_parent(&member, &leader);
                }
            }
            let default_id = match &records {
                Some(records) => records
                    .agents()
                    .await?
                    .into_iter()
                    .find(|record| record.default)
                    .map(|record| record.id),
                None => None,
            }
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let _ = directory.default_agent_id.set(default_id);
            let index = AgentIndex {
                directory,
                activity: ctx.require_at(&self.activity)?,
                builder,
                session_defaults: self.config.session_defaults.clone(),
                ctx: OnceLock::from(ctx.clone()),
                loader: OnceLock::from(((*loader).clone(), self.root.clone())),
                startup_timeout: self.config.startup_timeout,
                records,
                session_store,
                settings,
                host_platform,
                agent_ops: tokio::sync::Mutex::new(()),
                selects_models: self.config.protected_profile(),
                stopping: CancellationToken::new(),
                #[cfg(feature = "testing")]
                close_hold: Arc::new(Mutex::new(None)),
                #[cfg(feature = "testing")]
                fork_prompt_hold: Arc::new(Mutex::new(None)),
                #[cfg(feature = "testing")]
                catalog_hold: Arc::new(Mutex::new(None)),
                #[cfg(feature = "testing")]
                external_publish_hold: Arc::new(Mutex::new(None)),
            };
            let index = Arc::new(index);
            let cleanup = index.clone();
            ctx.effect(move || async move {
                cleanup.stopping.cancel();
                Ok(())
            })?;
            if self.config.session_execution {
                index.install_default().await.map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(
                        format!("default Agent failed: {error}").into(),
                    ))
                })?;
            }
            ctx.provide_as::<AgentIndex>(index.clone())?;
            #[cfg(feature = "testing")]
            if let Some(probe) = &self.probe {
                probe.note_agents_applied();
            }
            if index.session_store.is_some() {
                let grace = self.config.idle_unload_after;
                ctx.effect(move || {
                    let stopping = index.stopping.clone();
                    let pass = tokio::spawn(async move {
                        let mut marks = HashMap::new();
                        loop {
                            tokio::select! {
                                _ = index.stopping.cancelled() => return,
                                _ = tokio::time::sleep(grace) => {}
                            }
                            index.unload_idle(&mut marks).await;
                        }
                    });
                    async move {
                        stopping.cancel();
                        pass.await.map_err(|error| {
                            rutis::Error::from(ErrorKind::PluginFailed(
                                format!("idle unload pass failed: {error}").into(),
                            ))
                        })
                    }
                })?;
            }
            Ok(Effect::Done)
        })
    }
}

pub(crate) fn group_row(
    builder: &AgentBuilder,
    session_row: serde_json::Value,
) -> serde_json::Value {
    builder.agent_row([
        serde_json::json!({ "id": "AgentScope", "name": "AgentScope" }),
        session_row,
    ])
}

async fn wait_for_agent_rows(
    loader: &Loader,
    instance: &Instance,
    stopping: &CancellationToken,
) -> Result<(), AgentError> {
    let mut waiting = Vec::new();
    for (name, result) in &instance.report {
        match result {
            InstanceResult::Active => {}
            InstanceResult::Waiting => waiting.push(name),
            InstanceResult::Failed(rutis_loader::LoaderError::Rejected { error, .. }) => {
                return Err(error.clone().into());
            }
            InstanceResult::Failed(error) => return Err(AgentError::Build(error.to_string())),
            InstanceResult::Skipped => return Err(AgentError::Build(format!("{name}: Skipped"))),
        }
    }
    if waiting.is_empty() {
        return Ok(());
    }
    dim_agent_runtime::active_rows(std::slice::from_ref(&instance.view), stopping).await?;
    let rows = loader.instance_rows(instance.view.instance());
    let mut views = Vec::with_capacity(waiting.len());
    for name in waiting {
        let (_, view) = rows
            .iter()
            .find(|(id, _)| id == name)
            .ok_or_else(|| AgentError::Build(format!("{name} did not start")))?;
        views.push(view.clone());
    }
    dim_agent_runtime::active_rows(&views, stopping).await
}

struct AgentSpec {
    builder: AgentBuilder,
    agent_id: String,
    default: bool,
    profile: Arc<std::sync::RwLock<AgentProfile>>,
    owner: Option<String>,
    execution: HostExecution,
}

pub(crate) fn register(builtins: &mut Modules) {
    builtins
        .builtins
        .register_with("AgentScope", |build: &Build, _: &NoConfig| {
            let spec = build.value::<AgentSpec>().ok_or_else(|| {
                rutis::Error::from(ErrorKind::PluginFailed(
                    "Agent created without its specification".into(),
                ))
            })?;
            Ok(AgentScopePlugin(spec))
        });
}

struct AgentScopePlugin(Arc<AgentSpec>);
impl Plugin for AgentScopePlugin {
    type Deps = (Arc<AgentDirectory>, Arc<Loader>);
    fn name(&self) -> &str {
        "AgentScope"
    }
    async fn apply(&self, ctx: &Ctx, (directory, loader): Self::Deps) -> rutis::Result {
        let spec = &self.0;
        let slot = Arc::new(Mutex::new(None));
        let sessions = ctx.plugin(SessionHost(slot.clone()));
        (&sessions).await.map_err(|error| {
            rutis::Error::from(ErrorKind::PluginFailed(
                format!("Session host failed: {error}").into(),
            ))
        })?;
        let sessions = match (sessions.state().state, slot.lock().unwrap().take()) {
            (FiberState::Active, Some(sessions)) => sessions,
            (state, _) => {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(
                    format!("Session host is {state:?}").into(),
                )));
            }
        };
        let host = Arc::new(AgentHost {
            agent: spec.builder.build((*loader).clone(), ctx),
            agent_id: spec.agent_id.clone(),
            default: spec.default,
            profile: spec.profile.clone(),
            owner: spec.owner.clone(),
            execution: spec.execution.clone(),
            ctx: sessions,
        });
        let owner = host.clone();
        let unloading = directory.clone();
        let agent_id = spec.agent_id.clone();
        ctx.effect(move || async move {
            let own_sessions: HashSet<String> = owner
                .agent
                .sessions()
                .into_iter()
                .map(|session| session.id().to_owned())
                .collect();
            unloading.forget_host(&owner, &own_sessions);
            let closed = owner.agent.close().await;
            unloading.settle_agent_sessions(&agent_id, Some(&own_sessions));
            closed.map_err(Into::into)
        })?;
        directory.register(host);
        Ok(())
    }
}

struct SessionHost(Arc<Mutex<Option<Ctx>>>);
impl Plugin for SessionHost {
    type Deps = ();
    fn name(&self) -> &str {
        "Sessions"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        *self.0.lock().unwrap() = Some(ctx.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
