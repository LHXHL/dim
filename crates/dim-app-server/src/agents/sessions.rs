//! The `sessions` process face, see `docs/design/contracts/agents.md`: Agents'
//! operations by id for process plugins in any language. The typed methods
//! live on [`AgentIndex`]; Agents' directory part, which never reloads, serves
//! them by name and looks up the index on each call.
use super::{AgentHost, AgentIndex};
use crate::protocol::{Empty, PROTOCOL_VERSION, SessionOrigin, session_cwd};
use dim_agent_capabilities::{
    permission::PermissionState, provider_service::ResolveRequest, timeline_tree::TimelineTree,
};
use dim_agent_runtime::{AgentError, Session, SessionConfig};
use dim_agent_types::{AgentEvent, ModelId, ModelSelection, PermissionPolicy};
use rutis::Ctx;
use rutis_bridge::session::caller_row;
use serde::{Deserialize, Serialize};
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
pub struct SessionPermissions(Ctx);
impl SessionPermissions {
    pub(crate) fn new(ctx: Ctx) -> Self {
        Self(ctx)
    }
}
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
                    .line(&request.branch_id)
                    .map(|owner| owner.get::<PermissionState>())?
                    .ok_or_else(|| SessionsError::reloading("Permission"))
            })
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
    /// Capped by the bound; absent: the starter's policy, else read-only.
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
    /// The workspace to create; requires the `sessions.launch.worktree` feature.
    /// See [managed worktrees §3](https://github.com/arcships/dim/blob/main/docs/design/worktree-management.md#3-创建).
    #[serde(default, deserialize_with = "crate::protocol::optional_worktree")]
    pub worktree: Option<crate::protocol::CreateWorktree>,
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
    policy: &'a Option<PermissionPolicy>,
    starter: &'a Option<SessionRef>,
    origin: &'a Option<LaunchOrigin>,
    title: &'a Option<String>,
    worktree: &'a Option<crate::protocol::CreateWorktree>,
}

fn launch_fingerprint(request: &LaunchRequest) -> Result<String, SessionsError> {
    let fingerprint = LaunchFingerprint {
        agent: &request.agent,
        cwd: &request.cwd,
        model: &request.model,
        policy: &request.policy,
        starter: &request.starter,
        origin: &request.origin,
        title: &request.title,
        worktree: &request.worktree,
    };
    serde_json::to_string(&fingerprint)
        .map_err(|error| SessionsError::rejected(format!("launchId fingerprint: {error}")))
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

    /// Creates a non-interactive Session whose policy is the request capped
    /// by the starter branch's current policy, or by the host's Session
    /// defaults without a starter.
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
            .hold()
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
                let host = self.host(request.agent.as_deref()).ok_or_else(|| {
                    let id = request.agent.as_deref().unwrap_or(self.default_agent_id());
                    match self.unavailable_agent(id) {
                        Some(reason) => SessionsError::Failed { message: reason },
                        None => SessionsError::AgentUnknown {
                            message: format!("unknown agent: {id}"),
                        },
                    }
                })?;
                let cwd = session_cwd(&request.cwd)
                    .await
                    .map_err(|error| SessionsError::rejected(error.message))?;
                let bound = match &request.starter {
                    Some(starter) => {
                        let lease = self.acquire(&starter.session_id).await?;
                        lease
                            .session
                            .line(&starter.branch_id)
                            .map(|owner| owner.get::<PermissionState>())?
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
                let mut config = super::session_config(&host.profile, &self.session_defaults);
                config.cwd = cwd;
                config.permission_policy = policy.clone();
                config.interactive = false;
                config.initial_title = request.title;
                if self.selects_models {
                    let selection = self
                        .provider_service()
                        .ok_or_else(|| SessionsError::reloading("model selection"))?;
                    config.model = selection
                        .resolve(ResolveRequest {
                            explicit: request.model.or_else(|| host.profile.model.clone()),
                            cwd: Some(config.cwd.clone()),
                        })
                        .await
                        .map_err(|error| SessionsError::Failed {
                            message: format!("model resolution: {error}"),
                        })?;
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
        let activity_owner = self.activity.clone();
        let created = tokio::spawn(async move {
            let _flight = flight;
            index
                .create_launch(
                    activity_owner,
                    activity,
                    host,
                    config,
                    origin,
                    request.worktree,
                    launch_key.clone(),
                )
                .await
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
            worktree: worktree.as_ref().map(|created| created.reply()),
        })
    }

    /// One launch's creation, holding process admission until it settles.
    #[allow(
        clippy::too_many_arguments,
        reason = "the launch's inputs are the request's fields"
    )]
    async fn create_launch(
        self: &Arc<Self>,
        activity_owner: Arc<super::ProcessActivity>,
        activity: u64,
        host: Arc<AgentHost>,
        config: SessionConfig,
        origin: Option<SessionOrigin>,
        worktree: Option<super::CreateWorktree>,
        launch_key: Option<crate::storage::LaunchKeyInput>,
    ) -> Result<(Session, Option<super::CreatedWorktree>), super::CreateSessionError> {
        let created = self
            .create_with_worktree(
                &host,
                config,
                PROTOCOL_VERSION,
                origin.unwrap_or(SessionOrigin::Internal),
                worktree,
                &self.stopping,
                launch_key.clone(),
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
                    let _ = self
                        .release_launch_key(launch_key.launch_id.clone(), launch_key.reserved_at_ms)
                        .await;
                }
                activity_owner.release(activity);
                return Err(error);
            }
        };
        self.retain_versions();
        let published = match &launch_key {
            Some(launch_key) => {
                self.set_launch_published(launch_key.launch_id.clone(), created.0.id().to_owned())
                    .await
            }
            None => Ok(()),
        };
        activity_owner.release(activity);
        published.map_err(super::CreateSessionError::Agent)?;
        Ok(created)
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

/// The `sessions` process face: Agents' operations by id, served by name to
/// the process plugins of every language. The face itself never reloads; each
/// call reads the Agents generation that holds the Session now.
pub struct Sessions {
    ctx: Ctx,
}
impl Sessions {
    pub(crate) fn new(ctx: Ctx) -> Self {
        Self { ctx }
    }

    fn index(&self) -> Result<Arc<AgentIndex>, SessionsError> {
        self.ctx
            .get::<AgentIndex>()
            .ok_or_else(|| SessionsError::reloading("the Agents index"))
    }
}

/// The reply of one `sessions` call: the operation's value, or its failure
/// with the code, the message and whether the caller may retry.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsReply<T> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<SessionsFailure>,
}
impl<T> SessionsReply<T> {
    fn value(value: T) -> Self {
        Self {
            ok: true,
            value: Some(value),
            error: None,
        }
    }
    fn done() -> Self {
        Self {
            ok: true,
            value: None,
            error: None,
        }
    }
    fn result(result: Result<T, SessionsError>) -> Self {
        match result {
            Ok(value) => Self::value(value),
            Err(error) => Self {
                ok: false,
                value: None,
                error: Some(SessionsFailure::new(error)),
            },
        }
    }
}

/// One failed call: the owner's code and message, and whether the caller may
/// retry exactly this call.
#[derive(Debug, Serialize)]
struct SessionsFailure {
    retryable: bool,
    #[serde(flatten)]
    error: SessionsError,
}
impl SessionsFailure {
    fn new(error: SessionsError) -> Self {
        Self {
            retryable: error.retryable(),
            error,
        }
    }
}

#[rutis::service(name = "sessions")]
impl Sessions {
    /// Creates a non-interactive Session whose policy is the request capped
    /// by the starter branch's current policy, or by the host's Session
    /// defaults without a starter.
    pub async fn launch(&self, request: LaunchRequest) -> SessionsReply<LaunchReply> {
        SessionsReply::result(match self.index() {
            Ok(index) => index.launch(request).await,
            Err(error) => Err(error),
        })
    }

    /// Answers whether Session `id` still exists: a closed Session with rows
    /// left exists, a deleted one does not.
    pub async fn exists(&self, request: SessionRequest) -> SessionsReply<ExistsReply> {
        SessionsReply::result(match self.index() {
            Ok(index) => index.exists(request).await,
            Err(error) => Err(error),
        })
    }

    /// Deletes Session `id` and its rows; refused while it is in use.
    pub async fn delete(&self, request: SessionRequest) -> SessionsReply<Empty> {
        SessionsReply::result(match self.index() {
            Ok(index) => index
                .delete(&request.session_id)
                .await
                .map(|_| Empty {})
                .map_err(SessionsError::from),
            Err(error) => Err(error),
        })
    }

    /// The current host bound on a new Session's policy.
    pub async fn permission_defaults(&self, _request: Empty) -> SessionsReply<PermissionPolicy> {
        SessionsReply::result(match self.index() {
            Ok(index) => {
                index
                    .until_unloaded(async { Ok(index.session_defaults.permission_policy.clone()) })
                    .await
            }
            Err(error) => Err(error),
        })
    }

    /// The line the Session's conversation is on.
    pub async fn default_branch_id(
        &self,
        request: SessionRequest,
    ) -> SessionsReply<DefaultBranchReply> {
        SessionsReply::result(match self.index() {
            Ok(index) => index.default_branch_id(request).await,
            Err(error) => Err(error),
        })
    }

    /// Pages the branch's own events through a fixed sequence.
    pub async fn history(&self, request: HistoryRequest) -> SessionsReply<HistoryPage> {
        SessionsReply::result(match self.index() {
            Ok(index) => index.history(request).await,
            Err(error) => Err(error),
        })
    }

    /// Calls one of a Session's data faces, or one of its lines', by id. A
    /// routed call from a runtime row is admitted only while that row lives
    /// (S2 §6.2).
    pub async fn call(&self, request: CallRequest) -> SessionsReply<serde_json::Value> {
        let row = caller_row().map(|caller| rutis::host::CtxHost::cancellation_token(caller.ctx()));
        let result = match self.index() {
            Ok(index) => {
                // Only the operations migrated to `InputQueue` race the index
                // generation: an admitted `idle` wait and the other routed
                // reads belong to the Session and finish across an Agents
                // reload.
                let migrated = request.service == "inputQueue";
                let operation = async {
                    index
                        .call(request, row.as_ref())
                        .await
                        .map_err(routed_error)
                };
                if migrated {
                    index.until_unloaded(operation).await
                } else {
                    operation.await
                }
            }
            // A routed call to a Session whose index is being replaced is
            // transient: the caller retries the Session it knows (#2127). A
            // read or a wait on a Session that stays loaded across the reload
            // is served by the directory meanwhile (#2227).
            Err(_) => held_read(&self.ctx.get::<crate::agents::AgentDirectory>(), request).await,
        };
        match result {
            Ok(value) => match value {
                Some(value) => SessionsReply::value(value),
                None => SessionsReply::done(),
            },
            Err(error) => SessionsReply::result(Err(error)),
        }
    }
}

/// A routed call while the Agents index is being replaced: a read or a wait on
/// a Session the directory still holds loaded runs there; anything else, or a
/// Session that is not loaded, answers the transient `session_reloading`.
async fn held_read(
    directory: &Option<Arc<crate::agents::AgentDirectory>>,
    request: CallRequest,
) -> Result<Option<serde_json::Value>, SessionsError> {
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

#[cfg(test)]
mod tests;
