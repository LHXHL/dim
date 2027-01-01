use super::launch::{LaunchStart, validate_launch_id};
use super::{AgentHost, AgentIndex, Session};
use crate::protocol::{PROTOCOL_VERSION, SessionOrigin, session_cwd};
pub use dim_agent_capabilities::{
    CallRequest, DefaultBranchReply, ExistsReply, HistoryPage, HistoryRequest, LaunchModelRequest,
    LaunchOrigin, LaunchReply, LaunchRequest, SessionPermissions, SessionPermissionsService,
    SessionRef, SessionRequest, Sessions, SessionsError, SessionsErrorKind, SessionsService,
    make_session_permissions, make_sessions,
};
use dim_agent_capabilities::{
    host::ModelPortError, model_provider::service::ResolveRequest, permission::PermissionState,
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::AgentError;
use dim_agent_types::{ModelId, ModelSelection, PermissionPolicy};
use rutis::Ctx;
use rutis::host::BoxFuture;
use serde::Serialize;
use std::{
    future::Future,
    sync::{Arc, atomic::Ordering},
};

struct PermissionsBackend(Ctx);

impl SessionPermissionsService for PermissionsBackend {
    fn permission(
        &self,
        request: SessionRef,
    ) -> BoxFuture<'_, std::result::Result<PermissionState, SessionsError>> {
        Box::pin(async move {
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
        })
    }
}

pub(crate) fn make_permissions_service(ctx: Ctx) -> SessionPermissions {
    make_session_permissions(Arc::new(PermissionsBackend(ctx)))
}

const fn launch_session_origin(origin: LaunchOrigin) -> SessionOrigin {
    match origin {
        LaunchOrigin::Automation => SessionOrigin::Automation,
    }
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

fn unknown_tools(
    session: &crate::agents::Session,
    tools: Option<&[String]>,
) -> Option<Vec<String>> {
    let tools = tools?;
    let registry = session
        .session_service::<dim_agent_capabilities::tool_registry::ToolRegistry>()
        .ok()?;
    let declared: std::collections::BTreeSet<String> = registry
        .declarations()
        .tools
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

const HISTORY_PAGE_LIMIT: usize = 256;

impl AgentIndex {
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
        self.check_local_cwd(std::path::Path::new(&cwd))
            .map_err(|error| SessionsError::rejected(error.message))?;
        Ok((host, cwd))
    }

    async fn resolve_launch_model(
        &self,
        host: &AgentHost,
        request: ResolveRequest,
        validating: bool,
    ) -> Result<ModelSelection, SessionsError> {
        let selection = self
            .provider_service()
            .ok_or_else(|| SessionsError::reloading("model selection"))?;
        let typed_errors = validating || request.reasoning_effort.is_some();
        let request = ResolveRequest {
            explicit: request.explicit.or_else(|| host.profile().model),
            ..request
        };
        selection
            .resolve(request)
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
                ResolveRequest {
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

    pub async fn launch(
        self: &Arc<Self>,
        request: LaunchRequest,
    ) -> Result<LaunchReply, SessionsError> {
        if self.is_draining() {
            return Err(SessionsError::reloading("daemon draining"));
        }
        let mut launch = None;
        if let Some(launch_id) = &request.launch_id {
            validate_launch_id(launch_id).map_err(SessionsError::rejected)?;
            let fingerprint = launch_fingerprint(&request)?;
            match self.begin_launch(launch_id, &fingerprint).await? {
                LaunchStart::Conflict => {
                    return Err(SessionsError::rejected(
                        "launchId was already used with a different request",
                    ));
                }
                LaunchStart::Existing { record, flight } => {
                    return self
                        .launch_from_key(record, &fingerprint, flight.token())
                        .await;
                }
                LaunchStart::Claimed(claim) => launch = Some(claim),
            }
        }
        crate::ProcessActivity::keep_typed(&self.activity, self.admission_ctx(), || async {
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
                                .line(&starter.branch_id)
                                .map(|owner| owner.get::<PermissionState>())?
                                .ok_or_else(|| {
                                    SessionsError::reloading("the starter's Permission")
                                })?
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
                    let profile = host.profile();
                    let mut config = super::session_config(&profile, &self.session_defaults);
                    config.cwd = cwd;
                    config.permission_policy = policy.clone();
                    config.interactive = false;
                    config.initial_title = request.title.clone();
                    if let Some(tools) = request.tools.clone() {
                        config.tools = Some(tools);
                    }
                    config.skills = request.skills.clone().or_else(|| profile.skills.clone());
                    if self.selects_models {
                        config.model = self
                            .resolve_launch_model(
                                &host,
                                ResolveRequest {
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
            if let Some(claim) = &mut launch
                && let Some(record) = self.reserve_launch(claim).await?
            {
                return self
                    .launch_from_key(record, claim.fingerprint(), claim.token())
                    .await;
            }
            let origin = request.origin.map(launch_session_origin);
            let policy_text =
                serde_json::to_string(&policy).map_err(|error| SessionsError::Failed {
                    message: format!("the effective launch policy: {error}"),
                })?;
            let launch_key = launch
                .as_ref()
                .map(|claim| claim.input(policy_text.clone(), None));
            let index = self.clone();
            let requested = request.tools.clone();
            let created = tokio::spawn(async move {
                let _claim = launch;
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
                crate::ProcessActivity::keep_typed(
                    &index.activity,
                    index.admission_ctx(),
                    || async {
                        let created = index
                            .create_with_worktree(
                                &host,
                                config,
                                PROTOCOL_VERSION,
                                origin.unwrap_or(SessionOrigin::Internal),
                                request.worktree,
                                launch_key.clone(),
                                Default::default(),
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
                                .set_launch_published(
                                    launch_key.launch_id.clone(),
                                    created.0.id().to_owned(),
                                )
                                .await
                                .map_err(super::CreateSessionError::Agent)?;
                        }
                        Ok::<_, super::CreateSessionError>(created)
                    },
                )
                .await
                .map_err(|_| {
                    super::CreateSessionError::Agent(AgentError::Reloading(
                        "process admission".into(),
                    ))
                })?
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
            let (session, _held, worktree) = match created {
                Ok(created) => created,
                Err(error) => return Err(launch_error(error)),
            };
            Ok(LaunchReply {
                session_id: session.id().to_owned(),
                policy,
                worktree,
            })
        })
        .await
        .map_err(|_| SessionsError::reloading("process admission"))?
    }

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

    pub async fn exists(&self, request: SessionRequest) -> Result<ExistsReply, SessionsError> {
        self.until_unloaded(async {
            Ok(ExistsReply {
                exists: self.session_exists(&request.session_id).await?,
            })
        })
        .await
    }

    pub(crate) async fn session_exists(&self, id: &str) -> dim_agent_runtime::Result<bool> {
        if self.stopping.is_cancelled() {
            return Err(AgentError::Reloading("the Agents index".into()));
        }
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
            return Ok(false);
        }
        if owned {
            return Ok(true);
        }
        match &self.session_store {
            Some(store) => store.has_records(id).await,
            None => Ok(false),
        }
    }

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

#[cfg(feature = "testing")]
pub trait SessionsTestBackend: Send + Sync {
    fn exists(&self, request: SessionRequest) -> BoxFuture<'_, Result<ExistsReply, SessionsError>>;
    fn default_branch_id(
        &self,
        request: SessionRequest,
    ) -> BoxFuture<'_, Result<DefaultBranchReply, SessionsError>>;
    fn call(
        &self,
        request: CallRequest,
    ) -> BoxFuture<'_, Result<Option<serde_json::Value>, SessionsError>>;
}

enum SessionsBackend {
    Live(Ctx),
    #[cfg(feature = "testing")]
    Mock(Arc<dyn SessionsTestBackend>),
}

impl SessionsBackend {
    fn live_ctx(&self) -> Result<&Ctx, SessionsError> {
        match self {
            Self::Live(ctx) => Ok(ctx),
            #[cfg(feature = "testing")]
            Self::Mock(_) => Err(SessionsError::Failed {
                message: "sessions test backend does not implement this operation".into(),
            }),
        }
    }

    fn index(&self) -> Result<Arc<AgentIndex>, SessionsError> {
        self.live_ctx()?
            .get::<AgentIndex>()
            .ok_or_else(|| SessionsError::reloading("the Agents index"))
    }
}

impl SessionsService for SessionsBackend {
    fn launch(&self, request: LaunchRequest) -> BoxFuture<'_, Result<LaunchReply, SessionsError>> {
        Box::pin(async move { self.index()?.launch(request).await })
    }

    fn validate_launch_model(
        &self,
        request: LaunchModelRequest,
    ) -> BoxFuture<'_, Result<(), SessionsError>> {
        Box::pin(async move { self.index()?.validate_launch_model(request).await })
    }

    fn exists(&self, request: SessionRequest) -> BoxFuture<'_, Result<ExistsReply, SessionsError>> {
        Box::pin(async move {
            #[cfg(feature = "testing")]
            if let Self::Mock(backend) = self {
                return backend.exists(request).await;
            }
            self.index()?.exists(request).await
        })
    }

    fn delete(
        &self,
        request: SessionRequest,
    ) -> BoxFuture<'_, Result<dim_agent_capabilities::Empty, SessionsError>> {
        Box::pin(async move {
            self.index()?
                .delete(&request.session_id)
                .await
                .map(|_| dim_agent_capabilities::Empty {})
                .map_err(SessionsError::from)
        })
    }

    fn permission_defaults(&self) -> BoxFuture<'_, Result<PermissionPolicy, SessionsError>> {
        Box::pin(async move {
            let index = self.index()?;
            index
                .until_unloaded(async { Ok(index.session_defaults.permission_policy.clone()) })
                .await
        })
    }

    fn default_branch_id(
        &self,
        request: SessionRequest,
    ) -> BoxFuture<'_, Result<DefaultBranchReply, SessionsError>> {
        Box::pin(async move {
            #[cfg(feature = "testing")]
            if let Self::Mock(backend) = self {
                return backend.default_branch_id(request).await;
            }
            self.index()?.default_branch_id(request).await
        })
    }

    fn history(
        &self,
        request: HistoryRequest,
    ) -> BoxFuture<'_, Result<HistoryPage, SessionsError>> {
        Box::pin(async move { self.index()?.history(request).await })
    }

    fn call(
        &self,
        request: CallRequest,
    ) -> BoxFuture<'_, Result<Option<serde_json::Value>, SessionsError>> {
        Box::pin(async move {
            #[cfg(feature = "testing")]
            if let Self::Mock(backend) = self {
                return backend.call(request).await;
            }
            let row = request.caller_token();
            match self.index() {
                Ok(index) => {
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
                Err(_) => match self.live_ctx() {
                    Ok(ctx) => {
                        held_read(&ctx.get::<crate::agents::AgentDirectory>(), request).await
                    }
                    Err(error) => Err(error),
                },
            }
        })
    }
}

pub(crate) fn make_sessions_service(ctx: Ctx) -> Sessions {
    make_sessions(Arc::new(SessionsBackend::Live(ctx)))
}

#[cfg(feature = "testing")]
pub fn sessions_from_test_backend(backend: Arc<dyn SessionsTestBackend>) -> Sessions {
    make_sessions(Arc::new(SessionsBackend::Mock(backend)))
}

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

fn index_reloading() -> SessionsError {
    SessionsError::SessionReloading {
        message: "the Agents index is reloading".into(),
    }
}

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
