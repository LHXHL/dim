use super::*;

impl CreatedWorktree {
    pub fn reply(&self) -> CreatedWorktreeReply {
        let directory = &self.prepared.directory;
        CreatedWorktreeReply {
            task_id: self.task_id.clone(),
            root: directory.root.to_string_lossy().into_owned(),
            cwd: self.prepared.subtree.to_string_lossy().into_owned(),
            repository: directory.repository.to_string_lossy().into_owned(),
            source_cwd: Some(self.prepared.source.to_string_lossy().into_owned()),
            base: self.base.clone(),
            branch: self.branch.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum WorktreeServiceError {
    #[error("{message}")]
    WorktreeUnavailable { message: String },
    #[error("{message}")]
    WorktreeInvalid { message: String },
    #[error("{message}")]
    WorktreeBranchExists { message: String },
    #[error("{message}")]
    WorktreeNotFound { message: String },
    #[error("{message}")]
    WorktreeInUse { message: String },
    #[error("{message}")]
    WorktreeGitFailed { message: String },
    #[error("{message}")]
    WorktreeStoreFailed { message: String },
    #[error("{message}")]
    WorktreeInterrupted { message: String },
    #[error("{message}")]
    StartFailed { message: String },
}

impl From<WorktreeError> for WorktreeServiceError {
    fn from(error: WorktreeError) -> Self {
        match error {
            WorktreeError::Unavailable(message) => Self::WorktreeUnavailable { message },
            WorktreeError::Invalid(message) => Self::WorktreeInvalid { message },
            WorktreeError::BranchExists(message) => Self::WorktreeBranchExists { message },
            WorktreeError::NotFound(message) => Self::WorktreeNotFound { message },
            WorktreeError::InUse(message) => Self::WorktreeInUse { message },
            WorktreeError::Git(message) => Self::WorktreeGitFailed { message },
            WorktreeError::Store(message) => Self::WorktreeStoreFailed { message },
            WorktreeError::Interrupted(message) => Self::WorktreeInterrupted { message },
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateWorktreeRequest {
    pub source: String,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWorktreeReply {
    pub worktree: CreatedWorktreeReply,
    pub result: serde_json::Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeListReply {
    pub worktrees: Vec<WorktreeView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PruneSelectionRequest {
    #[serde(default)]
    pub older_than_ms: Option<u64>,
    #[serde(default)]
    pub keep: Option<usize>,
    pub force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveWorktreeRequest {
    pub task_id: String,
    pub force: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveWorktreeReply {
    pub removed: bool,
}

pub(super) struct ServiceOutcome {
    reply: CreatedWorktreeReply,
    result: serde_json::Value,
    discard: Box<dyn FnOnce() -> BoxFuture<'static, dim_agent_runtime::Result<()>> + Send>,
}

impl CreationOutcome for ServiceOutcome {
    fn discard(self) -> BoxFuture<'static, ()> {
        let discard = self.discard;
        Box::pin(async move {
            if let Err(error) = discard().await {
                tracing::warn!(%error, "the create callback's discard failed");
            }
        })
    }
}

#[derive(Serialize)]
#[serde(transparent)]
pub struct CancellableCreateWorktreeReply(rutis_bridge::session::Dynamic);

fn worktree_service_failure(error: WorktreeServiceError) -> rutis_bridge::session::Error {
    let message = error.to_string();
    let data = serde_json::to_value(&error).ok();
    let code = data
        .as_ref()
        .and_then(|value| value.get("code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("WorktreeServiceError")
        .to_owned();
    rutis_bridge::exports::failure("WorktreeServiceError", &code, message, data)
}

pub struct ManagedWorktreesService(Arc<ManagedWorktrees>);

#[rutis::service(name = "managedWorktrees")]
impl ManagedWorktreesService {
    pub fn create(
        &self,
        request: CreateWorktreeRequest,
        start: impl FnOnce(
            CreatedWorktreeReply,
        ) -> BoxFuture<'static, dim_agent_runtime::Result<serde_json::Value>>
        + Send
        + 'static,
        discard: impl FnOnce() -> BoxFuture<'static, Result<(), AgentError>> + Send + 'static,
    ) -> Result<CancellableCreateWorktreeReply, WorktreeServiceError> {
        let owner = self.0.clone();
        let call = async move {
            let start = move |created: CreatedWorktree| -> BoxFuture<
                'static,
                Result<ServiceOutcome, AgentError>,
            > {
                Box::pin(async move {
                    let reply = created.reply();
                    let result = start(reply.clone()).await?;
                    Ok(ServiceOutcome {
                        reply,
                        result,
                        discard: Box::new(discard),
                    })
                })
            };
            match owner
                .create(
                    PathBuf::from(request.source),
                    request.base,
                    request.branch,
                    start,
                )
                .await
            {
                Ok(creation) => {
                    let (_created, outcome) = creation.adopt();
                    rutis_bridge::session::arg(&CreateWorktreeReply {
                        worktree: outcome.reply,
                        result: outcome.result,
                    })
                }
                Err(CreateError::Worktree(error)) => Err(worktree_service_failure(error.into())),
                Err(CreateError::Start(error)) => Err(worktree_service_failure(
                    WorktreeServiceError::StartFailed {
                        message: error.to_string(),
                    },
                )),
            }
        };
        Ok(CancellableCreateWorktreeReply(
            rutis_bridge::session::Dynamic(rutis_bridge::session::Value::cancellable_future(call)),
        ))
    }

    pub async fn list(
        &self,
        _request: crate::protocol::Empty,
    ) -> Result<WorktreeListReply, WorktreeServiceError> {
        let worktrees = self.0.list(&CancellationToken::new()).await?;
        Ok(WorktreeListReply { worktrees })
    }

    pub async fn prune_selection(
        &self,
        request: PruneSelectionRequest,
    ) -> Result<PruneSelection, WorktreeServiceError> {
        if request.older_than_ms.is_some() == request.keep.is_some() {
            return Err(WorktreeServiceError::WorktreeInvalid {
                message: "exactly one of olderThanMs or keep is required".into(),
            });
        }
        self.0
            .prune_selection(
                request.older_than_ms.map(Duration::from_millis),
                request.keep,
                request.force,
                &CancellationToken::new(),
            )
            .await
            .map_err(Into::into)
    }

    pub async fn remove(
        &self,
        request: RemoveWorktreeRequest,
    ) -> Result<RemoveWorktreeReply, WorktreeServiceError> {
        let removed = self
            .0
            .remove(&request.task_id, request.force, &CancellationToken::new())
            .await?;
        Ok(RemoveWorktreeReply { removed })
    }
}

pub struct ManagedWorktreesPlugin {
    sessions: Key<SessionStore>,
    methods: Key<ManagementMethods>,
    root: PathBuf,
    #[cfg(feature = "testing")]
    probe: Option<Arc<crate::AssemblyProbe>>,
}

impl ManagedWorktreesPlugin {
    pub fn new(names: &Names<'_>, home: PathBuf) -> rutis::Result<Self> {
        Ok(Self {
            sessions: names.key()?,
            methods: names.key()?,
            root: home.join("worktrees"),
            #[cfg(feature = "testing")]
            probe: None,
        })
    }

    #[cfg(feature = "testing")]
    pub fn with_probe(mut self, probe: Option<Arc<crate::AssemblyProbe>>) -> Self {
        self.probe = probe;
        self
    }
}

impl DynPlugin for ManagedWorktreesPlugin {
    fn name(&self) -> &str {
        "ManagedWorktrees"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.sessions.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let sessions = ctx.require_at(&self.sessions)?;
            let methods = ctx.require_at(&self.methods)?;
            let managed = Arc::new(ManagedWorktrees::new(self.root.clone(), sessions));
            #[cfg(feature = "testing")]
            if let Some(probe) = &self.probe {
                probe.hold_provider().await;
            }
            ctx.provide_as::<ManagedWorktrees>(managed.clone())?;
            ctx.provide_as::<ManagedWorktreesService>(Arc::new(ManagedWorktreesService(
                managed.clone(),
            )))?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "worktree",
                vec![
                    MethodDecl::new("worktree.list", false, Interruption::Report),
                    MethodDecl::new("worktree.remove", true, Interruption::Drain),
                    MethodDecl::new("worktree.prune", true, Interruption::Drain),
                ],
                Arc::new(move |call, cancel, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let managed = managed.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "worktree.list" => {
                                let _: ListParams = params(value)?;
                                let worktrees =
                                    managed.list(&cancel).await.map_err(|error| error.rpc())?;
                                reply(ListReply { worktrees })
                            }
                            "worktree.remove" => {
                                let request: RemoveParams = params(value)?;
                                let removed = managed
                                    .remove(&request.task_id, request.force, &cancel)
                                    .await
                                    .map_err(|error| error.rpc())?;
                                reply(RemoveReply { removed })
                            }
                            "worktree.prune" => {
                                let request: PruneParams = params(value)?;
                                if request.older_than.is_some() == request.keep.is_some() {
                                    return Err(RpcError::invalid(
                                        "exactly one of olderThan or keep is required",
                                    ));
                                }
                                let older_than = request
                                    .older_than
                                    .as_deref()
                                    .map(parse_duration)
                                    .transpose()?;
                                let selection = managed
                                    .prune_selection(
                                        older_than,
                                        request.keep,
                                        request.force,
                                        &cancel,
                                    )
                                    .await
                                    .map_err(|error| error.rpc())?;
                                let mut removed = Vec::new();
                                let mut failed = Vec::new();
                                if request.apply {
                                    let selected = if request.task_ids.is_empty() {
                                        selection
                                            .candidates
                                            .iter()
                                            .map(|candidate| candidate.task_id.clone())
                                            .collect()
                                    } else {
                                        request.task_ids.clone()
                                    };
                                    for task_id in selected {
                                        match managed.remove(&task_id, request.force, &cancel).await
                                        {
                                            Ok(_) => removed.push(task_id),
                                            Err(error) => {
                                                failed.push(PruneFailure {
                                                    task_id,
                                                    code: error.code().to_owned(),
                                                    message: error.message().to_owned(),
                                                });
                                            }
                                        }
                                    }
                                }
                                reply(PruneReply {
                                    candidates: selection.candidates,
                                    kept: selection.kept,
                                    removed,
                                    failed,
                                })
                            }
                            _ => unreachable!("registered worktree management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ListParams {}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RemoveParams {
    task_id: String,
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PruneParams {
    #[serde(default)]
    older_than: Option<String>,
    #[serde(default)]
    keep: Option<usize>,
    #[serde(default)]
    task_ids: Vec<String>,
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    force: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListReply {
    worktrees: Vec<WorktreeView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RemoveReply {
    removed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PruneReply {
    candidates: Vec<WorktreeView>,
    kept: Vec<KeptWorktree>,
    removed: Vec<String>,
    failed: Vec<PruneFailure>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PruneFailure {
    task_id: String,
    code: String,
    message: String,
}

pub(super) fn parse_duration(text: &str) -> Result<Duration, RpcError> {
    let mut chars = text.chars();
    let unit = chars
        .next_back()
        .ok_or_else(|| RpcError::invalid(format!("{text} is not a duration")))?;
    let count: u64 = chars
        .as_str()
        .parse()
        .map_err(|_| RpcError::invalid(format!("{text} is not a duration")))?;
    let seconds = match unit {
        'd' => 24 * 60 * 60,
        'h' => 60 * 60,
        'm' => 60,
        _ => return Err(RpcError::invalid(format!("{text} is not a duration"))),
    };
    Ok(Duration::from_secs(count.checked_mul(seconds).ok_or_else(
        || RpcError::invalid(format!("{text} is too long")),
    )?))
}
