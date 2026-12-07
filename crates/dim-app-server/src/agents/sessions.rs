//! The `sessions` process service, see
//! `docs/design/appserver/sessions-service.md`: named, data-only access to
//! Sessions for process plugins in any language. The typed methods live on
//! [`AgentIndex`]; Agents' directory part, which never reloads, serves them by
//! name and looks up the index on each call.
use super::{AgentHost, AgentIndex, Session};
use crate::protocol::{Empty, PROTOCOL_VERSION, SessionId, SessionOrigin, session_cwd};
use dim_agent_capabilities::{
    host::{ModelPortError, ModelSelectionRequest},
    permission::PermissionState,
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::AgentError;
use dim_agent_types::{AgentEvent, ModelId, ModelSelection, PermissionPolicy};
use rutis::Ctx;
use rutis::host::BoxFuture;
use rutis_bridge::session::{HostDispatch, Reply, Value, caller_row};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// A call by id to a data face of a Session, or of one of its lines.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallRequest {
    pub session_id: String,
    /// The line whose faces this call reaches; absent: the Session's own.
    #[serde(default)]
    pub line_id: Option<String>,
    pub service: String,
    pub method: String,
    /// The method's arguments, in order.
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
}

/// A branch of a Session.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRef {
    pub session_id: String,
    pub branch_id: String,
}

/// Read-only policy access through the stable Agents directory.
pub struct SessionPermissions(pub(crate) Ctx);
#[rutis::service]
impl SessionPermissions {
    /// Reads the branch's dispatched policy while holding its Session lease.
    pub async fn permission(
        &self,
        request: SessionRef,
    ) -> std::result::Result<PermissionState, SessionsError> {
        let index = self
            .0
            .get::<AgentIndex>()
            .ok_or_else(|| SessionsError::reloading("the Agents index"))?;
        index
            .until_unloaded(async {
                let lease = index.acquire(&request.session_id).await?;
                lease
                    .session
                    .get::<PermissionState>(&request.branch_id)?
                    .ok_or_else(|| SessionsError::reloading("Permission"))
            })
            .await
    }

    /// Reads the current host bound without creating or choosing a Session.
    pub async fn permission_defaults(
        &self,
        _request: Empty,
    ) -> std::result::Result<PermissionPolicy, SessionsError> {
        let index = self
            .0
            .get::<AgentIndex>()
            .ok_or_else(|| SessionsError::reloading("the Agents index"))?;
        index
            .until_unloaded(async { Ok(index.session_defaults.permission_policy.clone()) })
            .await
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchRequest {
    /// Stable caller key for a retryable launch; absent: create every time.
    #[serde(default)]
    pub launch_id: Option<String>,
    /// Agent id; absent: the default Agent.
    #[serde(default)]
    pub agent: Option<String>,
    pub cwd: String,
    /// Replaces the Agent profile's model.
    #[serde(default)]
    pub model: Option<ModelId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub reasoning_effort: Option<String>,
    /// The effective policy: the request capped by the bound; absent: the
    /// starter's policy, or read-only without a starter. The bound without a
    /// starter is the host's Session defaults.
    #[serde(default)]
    pub policy: Option<PermissionPolicy>,
    /// The branch whose current policy bounds the launch; absent: the host's
    /// Session defaults.
    #[serde(default)]
    pub starter: Option<SessionRef>,
    /// The class of work the launch runs; absent: the caller's own work, which
    /// makes the Session `internal`.
    #[serde(default)]
    pub origin: Option<LaunchOrigin>,
    /// The title the caller knows for the Session before its first input
    /// (#1421). Agents only checks that it is a string; SessionTitle applies
    /// its text rules and writes it as the first manual title.
    #[serde(default)]
    pub title: Option<String>,
    /// The tools the Session declares, in this order; absent: every tool
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    /// The Skills the Session offers; absent: every Skill available to its
    /// cwd.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    /// The workspace to create; requires the `sessions.launch.worktree` feature.
    /// See [managed worktrees §3](https://github.com/arcships/dim/blob/main/docs/design/worktree-management.md#3-创建).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::protocol::optional_worktree"
    )]
    pub worktree: Option<crate::protocol::CreateWorktree>,
}
/// The selection inputs accepted by the read-only launch check.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchModelRequest {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub reasoning_effort: Option<String>,
}

/// The creation origins a `sessions.launch` caller may declare: work a saved
/// configuration runs with no person present. A closed enum, so a caller
/// names a purpose the App Server owns rather than a free-form visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchOrigin {
    Automation,
}
impl LaunchOrigin {
    /// The stored origin this declared class names.
    pub const fn session_origin(self) -> SessionOrigin {
        match self {
            Self::Automation => SessionOrigin::Automation,
        }
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchReply {
    pub session_id: String,
    /// The effective policy the Session was created with.
    pub policy: PermissionPolicy,
    /// The created workspace for `sessions.launch.worktree`; omitted if not requested.
    /// See [managed worktrees §3](https://github.com/arcships/dim/blob/main/docs/design/worktree-management.md#3-创建).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<crate::worktrees::CreatedWorktreeReply>,
}

fn launch_error(error: super::CreateSessionError) -> SessionsError {
    match error {
        super::CreateSessionError::Agent(error @ AgentError::Reloading(_)) => error.into(),
        super::CreateSessionError::Agent(error) => SessionsError::Failed {
            message: error.to_string(),
        },
        super::CreateSessionError::Worktree(error) => SessionsError::Failed {
            message: format!("{}: {}", error.code(), error.message()),
        },
        super::CreateSessionError::Rpc(error) => SessionsError::Failed {
            message: error.message,
        },
    }
}

static NEXT_FLIGHT: AtomicU64 = AtomicU64::new(1);

struct LaunchFlight {
    launch_id: Option<String>,
    token: u64,
    flights: Arc<Mutex<HashMap<String, u64>>>,
}

impl LaunchFlight {
    fn try_new(
        flights: Arc<Mutex<HashMap<String, u64>>>,
        launch_id: Option<String>,
    ) -> Option<Self> {
        let token = NEXT_FLIGHT.fetch_add(1, Ordering::AcqRel);
        if let Some(launch_id) = &launch_id {
            let mut flights = flights.lock().expect("launch flights");
            if flights.contains_key(launch_id) {
                return None;
            }
            flights.insert(launch_id.clone(), token);
        }
        Some(Self {
            launch_id,
            token,
            flights,
        })
    }

    fn token(&self) -> Option<u64> {
        self.launch_id.as_ref().map(|_| self.token)
    }

    fn is_other(&self, launch_id: &str, own: Option<u64>) -> bool {
        self.flights
            .lock()
            .expect("launch flights")
            .get(launch_id)
            .is_some_and(|token| Some(*token) != own)
    }
}

impl Drop for LaunchFlight {
    fn drop(&mut self) {
        if let Some(launch_id) = &self.launch_id {
            let mut flights = self.flights.lock().expect("launch flights");
            if flights.get(launch_id) == Some(&self.token) {
                flights.remove(launch_id);
            }
        }
    }
}

#[derive(Serialize)]
struct LaunchFingerprint<'a> {
    agent: &'a Option<String>,
    cwd: &'a str,
    model: &'a Option<ModelId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: &'a Option<String>,
    policy: &'a Option<PermissionPolicy>,
    starter: &'a Option<SessionRef>,
    origin: &'a Option<LaunchOrigin>,
    title: &'a Option<String>,
    /// A launch stored before these fields existed omits both keys; an omitted
    /// list must keep that fingerprint, while a present one changes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: &'a Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skills: &'a Option<Vec<String>>,
    worktree: &'a Option<crate::protocol::CreateWorktree>,
}

fn launch_fingerprint(request: &LaunchRequest) -> Result<String, SessionsError> {
    let fingerprint = LaunchFingerprint {
        agent: &request.agent,
        cwd: &request.cwd,
        model: &request.model,
        reasoning_effort: &request.reasoning_effort,
        policy: &request.policy,
        starter: &request.starter,
        origin: &request.origin,
        title: &request.title,
        tools: &request.tools,
        skills: &request.skills,
        worktree: &request.worktree,
    };
    serde_json::to_string(&fingerprint)
        .map_err(|error| SessionsError::rejected(format!("launchId fingerprint: {error}")))
}

/// Refuses a launch whose `field` list names one thing twice or names nothing.
fn distinct_names(names: &Option<Vec<String>>, field: &str) -> Result<(), SessionsError> {
    let Some(names) = names else {
        return Ok(());
    };
    let mut seen = std::collections::BTreeSet::new();
    for name in names {
        if name.trim().is_empty() {
            return Err(SessionsError::rejected(format!(
                "{field} names must not be empty"
            )));
        }
        if !seen.insert(name) {
            return Err(SessionsError::rejected(format!(
                "{field} {name} is listed twice"
            )));
        }
    }
    Ok(())
}

/// The requested tools the Session declares none of: a name no tool source
/// offers is a mistyped mount list, not a tool the Session runs without.
/// `None` when the Session's tools cannot be read, which leaves the mount list
/// as the Session reads it.
fn unknown_tools(
    session: &crate::agents::Session,
    tools: Option<&[String]>,
) -> Option<Vec<String>> {
    let tools = tools?;
    let registry = session
        .session_service::<dim_agent_capabilities::tool_registry::ToolRegistry>()
        .ok()?;
    let declared: std::collections::BTreeSet<String> = registry
        .definitions()
        .into_iter()
        .map(|definition| definition.name)
        .collect();
    Some(
        tools
            .iter()
            .filter(|name| !declared.contains(*name))
            .cloned()
            .collect(),
    )
}

fn unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// One Session named by its id: `exists` (§6.9) and `defaultBranchId`
/// (§6.10).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRequest {
    pub session_id: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistsReply {
    pub exists: bool,
}
/// The line the Session's conversation is on (§6.10).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultBranchReply {
    pub default_branch_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryRequest {
    pub session_id: String,
    pub branch_id: String,
    /// Exclusive lower bound that ends a batch; absent: the branch start.
    #[serde(default)]
    pub after: Option<u64>,
    /// At most the published head; absent: the head.
    #[serde(default)]
    pub through: Option<u64>,
    /// A fixed-prefix read: `through` is the published head, which must
    /// reach this sequence.
    #[serde(default)]
    pub at_least: Option<u64>,
    /// Events per page before the page runs to the end of its batch;
    /// 1 to 256, absent: 256.
    #[serde(default)]
    pub limit: Option<usize>,
}
/// The default and largest `history` page: paging bounds each reply that
/// crosses the bridge (sessions service D11).
const HISTORY_PAGE_LIMIT: usize = 256;
/// The branch's own events in `(after, through]`, ending on a batch boundary.
#[derive(Debug, Serialize)]
pub struct HistoryPage {
    pub through: u64,
    pub events: Vec<Arc<AgentEvent>>,
}

/// A Session service failure; generated exports throw this serde value.
#[derive(Debug, Clone, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SessionsError {
    #[error("{message}")]
    Rejected { message: String },
    /// A routed call could not select its target. These are the same codes a
    /// Session's own scope answers: `no_session`, `session_closing`,
    /// `session_reloading` (retryable), `session_unavailable`, `no_line`,
    /// `no_service`, `not_data_face`, `method_not_routable` and `wrong_scope`.
    #[error("{message}")]
    NoSession { message: String },
    #[error("{message}")]
    SessionClosing { message: String },
    #[error("{message}")]
    SessionReloading { message: String },
    /// The Session exists but cannot load; `reason` says why.
    #[error("{message}")]
    SessionUnavailable { message: String, reason: String },
    /// The line is not the Session's, or it is gone; `line` names it.
    #[error("{message}")]
    NoLine { message: String, line: String },
    /// The target was selected but does not provide `service`.
    #[error("{message}")]
    NoService { message: String, service: String },
    #[error("{message}")]
    NotDataFace { message: String, service: String },
    #[error("{message}")]
    MethodNotRoutable {
        message: String,
        service: String,
        method: String,
    },
    #[error("{message}")]
    WrongScope {
        message: String,
        service: String,
        group: String,
    },
    /// The target owner's own failure, with the name and message it wrote and
    /// whether the owner says it may be retried.
    #[error("{message}")]
    Routed {
        name: String,
        /// The code the owner reported, when its error carries one.
        owner_code: Option<String>,
        message: String,
        /// The owner's failure as data, when its error type carries a serde
        /// value.
        data: Option<Box<serde_json::Value>>,
        retryable: bool,
    },
    #[error("{message}")]
    AgentUnknown { message: String },
    #[error("{message}")]
    SessionClosed { message: String },
    #[error("{message}")]
    BranchMissing { message: String },
    #[error("{message}")]
    BranchEnded { message: String },
    #[error("{message}")]
    Reloading { message: String },
    #[error("{message}")]
    FutureSequence { message: String },
    #[error("{message}")]
    Ambiguous { message: String },
    #[error("{message}")]
    PublicationUnknown { message: String },
    #[error("{message}")]
    Failed { message: String },
}
impl SessionsError {
    fn rejected(message: impl Into<String>) -> Self {
        Self::Rejected {
            message: message.into(),
        }
    }
    fn reloading(what: &str) -> Self {
        Self::Reloading {
            message: format!("{what} is reloading"),
        }
    }
    /// The caller may retry, after lookup/history where a write may have committed.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Reloading { .. }
                | Self::PublicationUnknown { .. }
                | Self::SessionReloading { .. }
                | Self::Routed {
                    retryable: true,
                    ..
                }
        )
    }
}
impl From<AgentError> for SessionsError {
    fn from(error: AgentError) -> Self {
        let message = error.to_string();
        match error {
            AgentError::Closed(_) => Self::SessionClosed { message },
            AgentError::UnknownBranch(_) => Self::BranchMissing { message },
            AgentError::BranchEnded(_) => Self::BranchEnded { message },
            AgentError::Reloading(_) => Self::Reloading { message },
            AgentError::PublicationUnknown(_) => Self::PublicationUnknown { message },
            AgentError::InvalidInput(_) => Self::Rejected { message },
            AgentError::AmbiguousSubmission(_) => Self::Ambiguous { message },
            _ => Self::Failed { message },
        }
    }
}

impl AgentIndex {
    /// Ends a call with `reloading` when this index generation unloads; the
    /// `sessions` service and its callers stay (§8.3).
    async fn until_unloaded<T>(
        &self,
        call: impl Future<Output = Result<T, SessionsError>>,
    ) -> Result<T, SessionsError> {
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => Err(SessionsError::reloading("the Agents index")),
            result = call => result,
        }
    }

    async fn launch_location(
        &self,
        agent: Option<&str>,
        cwd: &str,
    ) -> Result<(Arc<AgentHost>, String), SessionsError> {
        let host = self.host(agent).ok_or_else(|| {
            let id = agent.unwrap_or(self.default_agent_id());
            match self.unavailable_agent(id) {
                Some(reason) => SessionsError::Failed { message: reason },
                None => SessionsError::AgentUnknown {
                    message: format!("unknown agent: {id}"),
                },
            }
        })?;
        let cwd = session_cwd(cwd)
            .await
            .map_err(|error| SessionsError::rejected(error.message))?;
        Ok((host, cwd))
    }

    async fn resolve_launch_model(
        &self,
        host: &AgentHost,
        request: ModelSelectionRequest,
        validating: bool,
    ) -> Result<ModelSelection, SessionsError> {
        let selection = self
            .model_selection()
            .ok_or_else(|| SessionsError::reloading("model selection"))?;
        let typed_errors = validating || request.reasoning_effort.is_some();
        let request = ModelSelectionRequest {
            explicit: request.explicit.or_else(|| host.profile.model.clone()),
            ..request
        };
        selection
            .resolve(request, self.stopping.clone())
            .await
            .map_err(|error| match error {
                ModelPortError::InvalidRequest { message }
                | ModelPortError::ModelUnavailable { message }
                    if typed_errors =>
                {
                    SessionsError::rejected(message)
                }
                ModelPortError::Cancelled { .. } | ModelPortError::OwnerClosed { .. }
                    if typed_errors =>
                {
                    SessionsError::reloading("model selection")
                }
                error => SessionsError::Failed {
                    message: format!("model resolution: {error}"),
                },
            })
    }

    async fn validate_launch_model(
        &self,
        request: LaunchModelRequest,
    ) -> Result<(), SessionsError> {
        self.until_unloaded(async {
            if !self.selects_models {
                return Err(SessionsError::rejected(
                    "Launch model overrides require a model catalog",
                ));
            }
            let (host, cwd) = self
                .launch_location(request.agent.as_deref(), &request.cwd)
                .await?;
            self.resolve_launch_model(
                &host,
                ModelSelectionRequest {
                    explicit: request.model,
                    cwd: Some(cwd),
                    reasoning_effort: request.reasoning_effort,
                },
                true,
            )
            .await?;
            Ok(())
        })
        .await
    }

    /// Creates a non-interactive Session whose policy is the request capped
    /// by the bound: the starter branch's current policy, or the host's
    /// Session defaults without a starter. A request that names neither a
    /// starter nor a policy is read-only.
    pub async fn launch(
        self: &Arc<Self>,
        request: LaunchRequest,
    ) -> Result<LaunchReply, SessionsError> {
        let mut reserved = false;
        let mut reserved_at = None;
        let mut flight = None;
        let launch = match &request.launch_id {
            Some(launch_id) => {
                if launch_id.is_empty() || launch_id.len() > 256 {
                    return Err(SessionsError::rejected(
                        "launchId must be 1 to 256 UTF-8 bytes",
                    ));
                }
                let fingerprint = launch_fingerprint(&request)?;
                let Some(flights) = self.launch_flights() else {
                    return Err(SessionsError::rejected(
                        "launchId requires the native store",
                    ));
                };
                let Some(claimed) = LaunchFlight::try_new(flights, Some(launch_id.clone())) else {
                    return Err(SessionsError::reloading("launch reservation"));
                };
                flight = Some(claimed);
                if let Some(record) = self.launch_key(launch_id.clone()).await? {
                    if record.fingerprint != fingerprint {
                        return Err(SessionsError::rejected(
                            "launchId was already used with a different request",
                        ));
                    }
                    if record.session_id.is_some() {
                        return self
                            .launch_from_key(
                                record,
                                &fingerprint,
                                flight.as_ref().and_then(LaunchFlight::token),
                            )
                            .await;
                    }
                    if flight
                        .as_ref()
                        .is_some_and(|flight| flight.is_other(launch_id, flight.token()))
                    {
                        return Err(SessionsError::reloading("launch reservation"));
                    }
                    let now = unix_millis();
                    if let Some(record) = self
                        .reclaim_launch_key(
                            launch_id.clone(),
                            fingerprint.clone(),
                            record.created_at_ms,
                            now,
                            0,
                        )
                        .await?
                    {
                        return self
                            .launch_from_key(
                                record,
                                &fingerprint,
                                flight.as_ref().and_then(LaunchFlight::token),
                            )
                            .await;
                    }
                    reserved = true;
                    reserved_at = Some(now);
                }
                Some((launch_id.clone(), fingerprint))
            }
            None => None,
        };
        let activity = self
            .activity
            .take_hold()
            .ok_or_else(|| SessionsError::reloading("process admission"))?;
        let (host, config, policy) = self
            .until_unloaded(async {
                if request.policy.as_ref().is_some_and(|policy| {
                    policy
                        .allowed_tools
                        .iter()
                        .chain(&policy.disallowed_tools)
                        .any(|name| name.trim().is_empty())
                }) {
                    return Err(SessionsError::rejected("Tool names must not be empty"));
                }
                distinct_names(&request.tools, "tool")?;
                distinct_names(&request.skills, "Skill")?;
                let (host, cwd) = self
                    .launch_location(request.agent.as_deref(), &request.cwd)
                    .await?;
                let bound = match &request.starter {
                    Some(starter) => {
                        let lease = self.acquire(&starter.session_id).await?;
                        lease
                            .session
                            .get::<PermissionState>(&starter.branch_id)?
                            .ok_or_else(|| SessionsError::reloading("the starter's Permission"))?
                            .policy
                    }
                    None => self.session_defaults.permission_policy.clone(),
                };
                let requested = match request.policy {
                    Some(policy) => policy,
                    None if request.starter.is_some() => bound.clone(),
                    None => PermissionPolicy::default(),
                };
                let policy = requested.cap(&bound);
                if let Some(name) = request
                    .tools
                    .iter()
                    .flatten()
                    .find(|name| policy.disallowed_tools.contains(name))
                {
                    return Err(SessionsError::rejected(format!(
                        "tool {name} is disallowed by the Session's policy"
                    )));
                }
                let mut config = super::session_config(&host.profile, &self.session_defaults);
                config.cwd = cwd;
                config.permission_policy = policy.clone();
                config.interactive = false;
                config.initial_title = request.title.clone();
                if let Some(tools) = request.tools.clone() {
                    config.tools = Some(tools);
                }
                config.skills = request.skills.clone();
                if self.selects_models {
                    config.model = self
                        .resolve_launch_model(
                            &host,
                            ModelSelectionRequest {
                                explicit: request.model,
                                cwd: Some(config.cwd.clone()),
                                reasoning_effort: request.reasoning_effort,
                            },
                            false,
                        )
                        .await?;
                } else if request.reasoning_effort.is_some() {
                    return Err(SessionsError::rejected(
                        "Reasoning effort requires a model catalog",
                    ));
                } else if let Some(model) = request.model {
                    config.model = ModelSelection {
                        provider_id: model.provider_id,
                        model_id: model.model_id,
                        capability_snapshot: None,
                        config: None,
                        metadata: None,
                    };
                }
                Ok((host, config, policy))
            })
            .await?;
        if !reserved && let Some((launch_id, fingerprint)) = &launch {
            let now = unix_millis();
            if let Some(record) = self
                .reserve_launch_key(launch_id.clone(), fingerprint.clone(), now)
                .await?
            {
                return self
                    .launch_from_key(
                        record,
                        fingerprint,
                        flight.as_ref().and_then(LaunchFlight::token),
                    )
                    .await;
            }
            reserved_at = Some(now);
        }
        let origin = request.origin.map(LaunchOrigin::session_origin);
        let policy_text =
            serde_json::to_string(&policy).map_err(|error| SessionsError::Failed {
                message: format!("the effective launch policy: {error}"),
            })?;
        let launch_key =
            launch
                .as_ref()
                .map(|(launch_id, fingerprint)| crate::storage::LaunchKeyInput {
                    launch_id: launch_id.clone(),
                    fingerprint: fingerprint.clone(),
                    policy: policy_text.clone(),
                    worktree: None,
                    reserved_at_ms: reserved_at.unwrap_or_default(),
                });
        let index = self.clone();
        let requested = request.tools.clone();
        let created = tokio::spawn(async move {
            let _flight = flight;
            let _activity = activity;
            let finish_index = index.clone();
            let finish = move |session: Session| -> BoxFuture<
                'static,
                Result<(), super::CreateSessionError>,
            > {
                let index = finish_index.clone();
                Box::pin(async move {
                    index.admit_tools(&session, requested.as_deref()).await
                })
            };
            let created = index
                .create_with_worktree(
                    &host,
                    config,
                    PROTOCOL_VERSION,
                    origin.unwrap_or(SessionOrigin::Internal),
                    request.worktree,
                    launch_key.clone(),
                    finish,
                )
                .await;
            let created = match created {
                Ok(created) => created,
                Err(error) => {
                    if let Some(launch_key) = &launch_key
                        && !matches!(
                            error,
                            super::CreateSessionError::Agent(AgentError::Reloading(_))
                        )
                    {
                        let _ = index
                            .release_launch_key(
                                launch_key.launch_id.clone(),
                                launch_key.reserved_at_ms,
                            )
                            .await;
                    }
                    return Err(error);
                }
            };
            index.retain_versions();
            if let Some(launch_key) = &launch_key {
                index
                    .set_launch_published(launch_key.launch_id.clone(), created.0.id().to_owned())
                    .await
                    .map_err(super::CreateSessionError::Agent)?;
            }
            Ok::<_, super::CreateSessionError>(created)
        })
        .await;
        let created = match created {
            Ok(created) => created,
            Err(error) => {
                return Err(SessionsError::Failed {
                    message: error.to_string(),
                });
            }
        };
        let (session, worktree) = match created {
            Ok(created) => created,
            Err(error) => return Err(launch_error(error)),
        };
        Ok(LaunchReply {
            session_id: session.id().to_owned(),
            policy,
            worktree,
        })
    }

    /// Keeps a created Session only when every tool its caller named is one
    /// the Session declares: a name no tool source offers is a mistyped mount
    /// list, so the Session is discarded instead of running without it.
    async fn admit_tools(
        &self,
        session: &Session,
        requested: Option<&[String]>,
    ) -> Result<(), super::CreateSessionError> {
        let missing = unknown_tools(session, requested).unwrap_or_default();
        if missing.is_empty() {
            return Ok(());
        }
        Err(super::CreateSessionError::Agent(AgentError::InvalidInput(
            format!("unknown tool: {}", missing.join(", ")),
        )))
    }

    async fn launch_from_key(
        self: &Arc<Self>,
        record: crate::storage::LaunchKeyRecord,
        fingerprint: &str,
        own_token: Option<u64>,
    ) -> Result<LaunchReply, SessionsError> {
        if record.fingerprint != fingerprint {
            return Err(SessionsError::rejected(
                "launchId was already used with a different request",
            ));
        }
        let Some(session_id) = record.session_id else {
            return Err(SessionsError::reloading("launch reservation"));
        };
        let exists = self
            .exists(SessionRequest {
                session_id: session_id.clone(),
            })
            .await?
            .exists;
        if !record.published {
            if self.launch_flights().is_some_and(|flights| {
                flights
                    .lock()
                    .expect("launch flights")
                    .get(&record.launch_id)
                    .is_some_and(|token| Some(*token) != own_token)
            }) {
                return Err(SessionsError::reloading("launch creation"));
            }
            if !exists {
                self.delete_launch_key(
                    record.launch_id.clone(),
                    session_id.clone(),
                    record.created_at_ms,
                )
                .await?;
                return Err(SessionsError::reloading("launch creation"));
            }
            self.set_launch_published(record.launch_id.clone(), session_id.clone())
                .await?;
        } else if !exists {
            return Err(SessionsError::SessionClosed {
                message: format!("Session {session_id} is closed"),
            });
        }
        let policy = record
            .policy
            .as_deref()
            .ok_or_else(|| SessionsError::Failed {
                message: "the stored launch policy is missing".into(),
            })
            .and_then(|text| {
                serde_json::from_str(text).map_err(|error| SessionsError::Failed {
                    message: format!("the stored launch policy is invalid: {error}"),
                })
            })?;
        let worktree = record
            .worktree
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| SessionsError::Failed {
                message: format!("the stored launch worktree is invalid: {error}"),
            })?;
        Ok(LaunchReply {
            session_id,
            policy,
            worktree,
        })
    }

    /// Answers whether Session `id` still exists (§6.9): it has an owner or
    /// SessionStore records, the facts `acquire` reads before it restores
    /// anything. A read: it creates no slot, takes no lease, acquires
    /// nothing, restores nothing and writes no event, so idle unload sees no
    /// effect. `false` means the Session was deleted; a closed, restorable
    /// Session is `true` because its rows remain.
    pub async fn exists(&self, request: SessionRequest) -> Result<ExistsReply, SessionsError> {
        self.until_unloaded(async {
            let id = &request.session_id;
            let (deleted, owned) = {
                let inner = self.directory.inner.lock().expect("agent index");
                (
                    inner
                        .sessions
                        .get(id)
                        .is_some_and(|slot| slot.deleted.load(Ordering::Acquire)),
                    inner.owner(id).is_some(),
                )
            };
            if deleted {
                return Ok(ExistsReply { exists: false });
            }
            if owned {
                return Ok(ExistsReply { exists: true });
            }
            let exists = match &self.session_store {
                Some(store) => store.has_records(id).await?,
                None => false,
            };
            Ok(ExistsReply { exists })
        })
        .await
    }

    /// The line the Session's conversation is on (§6.10): the tree's current
    /// default, read from the tree owner and not from history. Like every
    /// method except `launch`, `delete` and `exists`, it acquires the Session,
    /// so an idle-unloaded one is restored for the answer.
    pub async fn default_branch_id(
        &self,
        request: SessionRequest,
    ) -> Result<DefaultBranchReply, SessionsError> {
        self.until_unloaded(async {
            let lease = self.acquire(&request.session_id).await?;
            let tree = lease.session.session_service::<TimelineTree>()?;
            Ok(DefaultBranchReply {
                default_branch_id: tree.directory().default,
            })
        })
        .await
    }

    /// Pages the branch's own events through a fixed sequence. A caller pages
    /// with `after` set to the last returned sequence until it reaches
    /// `through`.
    pub async fn history(&self, request: HistoryRequest) -> Result<HistoryPage, SessionsError> {
        self.until_unloaded(async {
            let limit = request.limit.unwrap_or(HISTORY_PAGE_LIMIT);
            if !(1..=HISTORY_PAGE_LIMIT).contains(&limit) {
                return Err(SessionsError::rejected(format!(
                    "limit must be between 1 and {HISTORY_PAGE_LIMIT}; read more pages by passing the last sequence as after"
                )));
            }
            if request.at_least.is_some() && request.through.is_some() {
                return Err(SessionsError::rejected(
                    "atLeast and through are mutually exclusive",
                ));
            }
            self.acquire(&request.session_id).await?;
            // An ended line is paged at its fixed head, from the archive the
            // tree keeps for it ([#2227]).
            let head = match self.line(&request.session_id, &request.branch_id) {
                Ok(line) => line.sequence(),
                Err(error) => {
                    let (_, session) = self
                        .session(&request.session_id)
                        .ok_or_else(|| SessionsError::from(error.clone()))?;
                    session
                        .session_service::<TimelineTree>()
                        .ok()
                        .and_then(|tree| tree.line(request.branch_id.clone()).ok())
                        .map(|entry| entry.head)
                        .ok_or_else(|| SessionsError::from(error))?
                }
            };
            let through = match (request.at_least, request.through) {
                (Some(bound), _) | (_, Some(bound)) if bound > head => {
                    return Err(SessionsError::FutureSequence {
                        message: format!("sequence {bound} is beyond the published head {head}"),
                    });
                }
                (None, Some(through)) => through,
                _ => head,
            };
            let after = request.after.unwrap_or(0);
            if after > through {
                return Err(SessionsError::rejected("after exceeds through"));
            }
            let events = self
                .history_page(
                    &request.session_id,
                    &request.branch_id,
                    after,
                    limit,
                    through,
                )
                .await?;
            Ok(HistoryPage { through, events })
        })
        .await
    }
}

/// `sessions` by name for every language: each call decodes one request
/// object, calls the current index and replies with one envelope,
/// `{ok: true, value}` or `{ok: false, error: {code, message, retryable}}`.
pub(crate) struct SessionsService(pub(crate) Ctx);
impl HostDispatch for SessionsService {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(json!({
            "launch": "async", "validateLaunchModel": "async", "exists": "async", "history": "async",
            "delete": "async", "defaultBranchId": "async", "call": "async",
        }))
    }
    fn invoke(&self, method: &str, args: Value) -> Reply {
        // A routed call from a runtime row is admitted only while that row
        // lives (S2 §6.2).
        let row = (method == "call")
            .then(caller_row)
            .flatten()
            .map(|caller| rutis::host::CtxHost::cancellation_token(caller.ctx()));
        let index = self.0.get::<AgentIndex>();
        let directory = self.0.get::<crate::agents::AgentDirectory>();
        let method = method.to_owned();
        let args = args.json();
        let operation = async move {
            match (index, args) {
                // A routed call to a Session whose index is being replaced is
                // transient: the caller retries the Session it knows (#2127).
                // A read or a wait on a Session that stays loaded across the
                // reload is served by the directory meanwhile (#2227).
                (None, Ok(args)) if method == "call" => held_read(&directory, args).await,
                (None, _) if method == "call" => Err(index_reloading()),
                (None, _) => Err(SessionsError::reloading("the Agents index")),
                (_, Err(error)) => Err(SessionsError::rejected(error.to_string())),
                (Some(index), Ok(args)) => call(&index, &method, args, row.as_ref()).await,
            }
        };
        Ok(Value::future(async move {
            match operation.await {
                Ok(reply) if reply.get("ok").is_some() => Ok(reply.into()),
                other => Ok(envelope(other)),
            }
        }))
    }
}

/// A routed call while the Agents index is being replaced: a read or a wait on
/// a Session the directory still holds loaded runs there; anything else, or a
/// Session that is not loaded, answers the transient `session_reloading`.
async fn held_read(
    directory: &Option<Arc<crate::agents::AgentDirectory>>,
    args: serde_json::Value,
) -> Result<serde_json::Value, SessionsError> {
    let request: CallRequest = request(args)?;
    let routed = directory
        .as_ref()
        .filter(|_| crate::agents::changes_nothing(&request))
        .and_then(|directory| directory.routed_session(&request.session_id));
    let Some(routed) = routed else {
        return Err(index_reloading());
    };
    crate::agents::route_call(routed.scope(), request)
        .await
        .map_err(routed_error)
        .map(call_reply)
}

/// What a routed call answers while the Agents index is being replaced: the
/// one transient answer, so a caller retries instead of treating the Session as
/// gone.
fn index_reloading() -> SessionsError {
    SessionsError::SessionReloading {
        message: "the Agents index is reloading".into(),
    }
}

/// The routing answer as this face reports it: its own kind for a target that
/// could not be selected, and the owner's failure as the owner wrote it.
fn routed_error(error: dim_agent_runtime::RouteError) -> SessionsError {
    use dim_agent_runtime::RouteError;
    let message = error.to_string();
    match error {
        RouteError::NoSession(_) => SessionsError::NoSession { message },
        RouteError::SessionClosing(_) => SessionsError::SessionClosing { message },
        RouteError::SessionReloading(_) => SessionsError::SessionReloading { message },
        RouteError::SessionUnavailable { reason, .. } => {
            SessionsError::SessionUnavailable { message, reason }
        }
        RouteError::NoLine { line, .. } | RouteError::LineEnded { line, .. } => {
            SessionsError::NoLine { message, line }
        }
        RouteError::NoService { service } => SessionsError::NoService { message, service },
        RouteError::Owner {
            name,
            code,
            data,
            reloading,
            ..
        } => SessionsError::Routed {
            name,
            owner_code: code,
            message,
            data,
            retryable: reloading,
        },
        RouteError::NotDataFace { service } => SessionsError::NotDataFace { message, service },
        RouteError::MethodNotRoutable { service, method } => SessionsError::MethodNotRoutable {
            message,
            service,
            method,
        },
        RouteError::WrongScope { service, group } => SessionsError::WrongScope {
            message,
            service,
            group,
        },
    }
}

fn envelope(result: Result<serde_json::Value, SessionsError>) -> Value {
    match result {
        Ok(value) => json!({"ok": true, "value": value}),
        Err(error) => {
            let mut failure = json!(error);
            failure["retryable"] = error.retryable().into();
            json!({"ok": false, "error": failure})
        }
    }
    .into()
}

fn request<T: DeserializeOwned>(args: serde_json::Value) -> Result<T, SessionsError> {
    let serde_json::Value::Array(args) = args else {
        return Err(SessionsError::rejected("expected one request object"));
    };
    let Ok([request]) = <[serde_json::Value; 1]>::try_from(args) else {
        return Err(SessionsError::rejected("expected one request object"));
    };
    serde_json::from_value(request).map_err(|error| SessionsError::rejected(error.to_string()))
}
fn reply(value: impl Serialize) -> Result<serde_json::Value, SessionsError> {
    Ok(serde_json::to_value(value).expect("sessions replies are JSON data"))
}

/// A routed call's success envelope. A method that answers nothing leaves
/// `value` out: a caller reads absent as `undefined`, while `null` stays the
/// owner's reply.
fn call_reply(value: Option<serde_json::Value>) -> serde_json::Value {
    let mut reply = serde_json::Map::new();
    reply.insert("ok".into(), serde_json::Value::Bool(true));
    if let Some(value) = value {
        reply.insert("value".into(), value);
    }
    serde_json::Value::Object(reply)
}

async fn call(
    index: &Arc<AgentIndex>,
    method: &str,
    args: serde_json::Value,
    row: Option<&tokio_util::sync::CancellationToken>,
) -> Result<serde_json::Value, SessionsError> {
    match method {
        "launch" => reply(index.launch(request(args)?).await?),
        "validateLaunchModel" => reply(index.validate_launch_model(request(args)?).await?),
        "exists" => reply(index.exists(request(args)?).await?),
        "defaultBranchId" => reply(index.default_branch_id(request(args)?).await?),
        "history" => reply(index.history(request(args)?).await?),
        "delete" => {
            let SessionId { session_id } = request(args)?;
            index.delete(&session_id).await?;
            reply(json!({}))
        }
        "call" => {
            let request: CallRequest = request(args)?;
            // Only the operations this PR migrated to InputQueue race the
            // index generation: an admitted `timelineContext.idle` wait and
            // the other routed reads belong to the Session and must finish
            // across an Agents reload.
            let migrated = request.service == "inputQueue";
            let operation = async { index.call(request, row).await.map_err(routed_error) };
            let result = if migrated {
                index.until_unloaded(operation).await
            } else {
                operation.await
            };
            result.map(call_reply)
        }
        _ => Err(SessionsError::rejected(format!(
            "unknown sessions method {method}"
        ))),
    }
}

#[cfg(test)]
mod tests;
