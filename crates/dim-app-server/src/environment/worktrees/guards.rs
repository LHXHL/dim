use super::*;

#[derive(Default)]
pub(super) struct PathState {
    pub(super) entries: HashMap<PathBuf, (u64, PathUse)>,
    pub(super) next: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PathUse {
    Creating,
    Removing,
}

impl PathUse {
    pub(super) fn verb(self) -> &'static str {
        match self {
            Self::Creating => "is being created",
            Self::Removing => "is being removed",
        }
    }
}

pub(super) struct PathReservation {
    pub(super) owner: Arc<ManagedWorktrees>,
    pub(super) path: PathBuf,
    pub(super) id: u64,
}

impl Drop for PathReservation {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .entries
            .get(&self.path)
            .is_some_and(|(id, _)| *id == self.id)
        {
            state.entries.remove(&self.path);
        }
    }
}

pub(super) struct CreationGuard {
    cleanup: Option<CreationCleanup>,
}

pub(super) struct CreationCleanup {
    pub(super) owner: Arc<ManagedWorktrees>,
    repository: PathBuf,
    root: PathBuf,
    branch: String,
    registration: PathReservation,
}

impl CreationGuard {
    pub(super) fn armed(
        owner: Arc<ManagedWorktrees>,
        repository: PathBuf,
        root: PathBuf,
        branch: String,
        registration: PathReservation,
    ) -> Self {
        Self {
            cleanup: Some(CreationCleanup {
                owner,
                repository,
                root,
                branch,
                registration,
            }),
        }
    }

    pub(super) fn disarm(&mut self) {
        self.cleanup = None;
    }

    pub(super) fn rollback(mut self) -> Option<tokio::task::JoinHandle<()>> {
        self.cleanup
            .take()
            .expect("an armed creation has cleanup state")
            .spawn()
    }
}

impl Drop for CreationGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            let _ = cleanup.spawn();
        }
    }
}

impl CreationCleanup {
    pub(super) fn spawn(self) -> Option<tokio::task::JoinHandle<()>> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        Some(handle.spawn(async move {
            let _registration = self.registration;
            if let Err(error) = self
                .owner
                .rollback_add(&self.repository, &self.root, &self.branch)
                .await
            {
                tracing::warn!(
                    root = %self.root.display(),
                    error = error.message(),
                    "an abandoned worktree creation could not be rolled back"
                );
            }
        }))
    }
}

pub(super) struct PendingCreation<T: CreationOutcome> {
    pub(super) worktree: CreatedWorktree,
    pub(super) value: T,
    pub(super) guard: CreationGuard,
}

pub struct Creation<T: CreationOutcome> {
    pub(super) pending: Option<PendingCreation<T>>,
}

impl<T: CreationOutcome> Creation<T> {
    pub fn value(&self) -> &T {
        &self
            .pending
            .as_ref()
            .expect("a creation has one result")
            .value
    }

    pub fn adopt(mut self) -> (CreatedWorktree, T) {
        let mut pending = self.pending.take().expect("a creation is adopted once");
        pending.guard.disarm();
        (pending.worktree, pending.value)
    }

    pub async fn discard(mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        pending.value.discard().await;
        if let Some(rollback) = pending.guard.rollback()
            && let Err(join) = rollback.await
        {
            tracing::warn!(%join, "the unadopted worktree rollback task failed");
        }
    }
}

impl<T: CreationOutcome> Drop for Creation<T> {
    fn drop(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            pending.value.discard().await;
            if let Some(rollback) = pending.guard.rollback()
                && let Err(join) = rollback.await
            {
                tracing::warn!(%join, "the unadopted worktree rollback task failed");
            }
        });
    }
}

pub enum CreateError<E> {
    Worktree(WorktreeError),
    Start(E),
}

impl<E> From<WorktreeError> for CreateError<E> {
    fn from(error: WorktreeError) -> Self {
        Self::Worktree(error)
    }
}

pub trait CreationOutcome: Send + 'static {
    fn discard(self) -> BoxFuture<'static, ()>;
}

impl CreationOutcome for serde_json::Value {
    fn discard(self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

pub(super) struct CallerLifetime {
    pub(super) token: CancellationToken,
}

impl Drop for CallerLifetime {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[derive(Debug, Clone)]
pub struct CreatedWorktree {
    pub task_id: String,
    pub prepared: PreparedWorktree,
    pub branch: String,
    pub base: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeView {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<String>,
    pub root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub dirty: usize,
    pub untracked: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at_ms: Option<i64>,
    pub sessions: Vec<String>,
    pub missing: bool,
    pub git_missing: bool,
    pub unknown: bool,
    pub unregistered: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneSelection {
    pub candidates: Vec<WorktreeView>,
    pub kept: Vec<KeptWorktree>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptWorktree {
    pub worktree: WorktreeView,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub enum WorktreeError {
    Unavailable(String),
    Invalid(String),
    BranchExists(String),
    NotFound(String),
    InUse(String),
    Git(String),
    Store(String),
    Interrupted(String),
}

impl WorktreeError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "worktree_unavailable",
            Self::Invalid(_) => "worktree_invalid",
            Self::BranchExists(_) => "worktree_branch_exists",
            Self::NotFound(_) => "worktree_not_found",
            Self::InUse(_) => "worktree_in_use",
            Self::Git(_) => "worktree_git_failed",
            Self::Store(_) => "worktree_store_failed",
            Self::Interrupted(_) => "worktree_interrupted",
        }
    }
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Unavailable(message)
            | Self::Invalid(message)
            | Self::BranchExists(message)
            | Self::NotFound(message)
            | Self::InUse(message)
            | Self::Git(message)
            | Self::Store(message)
            | Self::Interrupted(message) => message,
        }
    }
    pub fn rpc(&self) -> RpcError {
        RpcError::app(-32000, self.code(), self.message())
    }
}

impl From<AgentError> for WorktreeError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::InvalidInput(message) => Self::Invalid(message),
            AgentError::InUse(message) => Self::InUse(message),
            AgentError::Cancelled(message) => Self::Interrupted(message),
            AgentError::Closed(_) | AgentError::Storage(_) | AgentError::StorageBusy(_) => {
                Self::Store(error.to_string())
            }
            other => Self::Store(other.to_string()),
        }
    }
}

pub(super) async fn managed_root(
    lookup: impl std::future::Future<Output = Result<PathBuf, WorktreeError>>,
    cancel: &CancellationToken,
) -> Result<Option<PathBuf>, WorktreeError> {
    let cancelled = || WorktreeError::Interrupted("the catalog read was cancelled".into());
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let root = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(cancelled()),
        root = lookup => root,
    };
    match root {
        Ok(root) => Ok(Some(root)),
        Err(error) => {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            tracing::warn!(
                error = error.message(),
                "the managed worktree root is unavailable; rows are not enriched"
            );
            Ok(None)
        }
    }
}
