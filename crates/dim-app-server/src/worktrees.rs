use crate::methods::ManagementMethods;
use crate::storage::{
    PreparedWorktree, RemovalError, SessionStore, WorktreeDirectory, WorktreeDirectoryRecord,
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::{AgentError, Names};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::{
    Error as BridgeError, HostDispatch, Reference, Value as BridgeValue, host_key,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_READ_TIMEOUT: Duration = Duration::from_secs(10);
const ALLOCATION_ATTEMPTS: usize = 3;

pub struct ManagedWorktrees {
    root: PathBuf,
    sessions: Arc<SessionStore>,
    paths: std::sync::Mutex<PathState>,
    #[cfg(feature = "testing")]
    removal_hold: std::sync::Mutex<Option<Arc<crate::UnregisteredRemovalHold>>>,
    #[cfg(feature = "testing")]
    recorded_removal_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
    #[cfg(feature = "testing")]
    creation_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
    #[cfg(feature = "testing")]
    creation_check_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
    #[cfg(feature = "testing")]
    rollback_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
    #[cfg(feature = "testing")]
    source_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
    #[cfg(feature = "testing")]
    task_id_hold: std::sync::Mutex<Option<String>>,
    #[cfg(feature = "testing")]
    handoff_hold: std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
}

#[derive(Default)]
struct PathState {
    entries: HashMap<PathBuf, (u64, PathUse)>,
    next: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathUse {
    Creating,
    Removing,
}

impl PathUse {
    fn verb(self) -> &'static str {
        match self {
            Self::Creating => "is being created",
            Self::Removing => "is being removed",
        }
    }
}

struct PathReservation {
    owner: Arc<ManagedWorktrees>,
    path: PathBuf,
    id: u64,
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

struct CreationGuard {
    cleanup: Option<CreationCleanup>,
}

struct CreationCleanup {
    owner: Arc<ManagedWorktrees>,
    repository: PathBuf,
    root: PathBuf,
    branch: String,
    registration: PathReservation,
}

impl CreationGuard {
    fn armed(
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

    fn disarm(&mut self) {
        self.cleanup = None;
    }

    fn rollback(mut self) -> Option<tokio::task::JoinHandle<()>> {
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
    fn spawn(self) -> Option<tokio::task::JoinHandle<()>> {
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

struct PendingCreation<T: CreationOutcome> {
    worktree: CreatedWorktree,
    value: T,
    guard: CreationGuard,
}

pub struct Creation<T: CreationOutcome> {
    pending: Option<PendingCreation<T>>,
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

struct CallerLifetime {
    token: CancellationToken,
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

async fn managed_root(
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

impl ManagedWorktrees {
    pub fn new(root: PathBuf, sessions: Arc<SessionStore>) -> Self {
        Self {
            root,
            sessions,
            paths: std::sync::Mutex::new(PathState::default()),
            #[cfg(feature = "testing")]
            removal_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            recorded_removal_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            creation_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            creation_check_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            rollback_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            source_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            task_id_hold: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            handoff_hold: std::sync::Mutex::new(None),
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_unregistered_removal(&self) -> Arc<crate::UnregisteredRemovalHold> {
        let hold = Arc::new(crate::UnregisteredRemovalHold::default());
        *self.removal_hold.lock().expect("removal hold") = Some(hold.clone());
        hold
    }

    #[cfg(feature = "testing")]
    async fn wait_for_unregistered_removal_hold(&self) {
        let hold = self.removal_hold.lock().expect("removal hold").take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_recorded_removal(&self) -> Arc<crate::WorktreeCreationHold> {
        hold_creation(&self.recorded_removal_hold)
    }

    #[cfg(feature = "testing")]
    async fn wait_for_recorded_removal_hold(&self) {
        let hold = self
            .recorded_removal_hold
            .lock()
            .expect("recorded removal hold")
            .take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    fn reserve_path(
        self: &Arc<Self>,
        path: PathBuf,
        use_: PathUse,
    ) -> Result<PathReservation, WorktreeError> {
        let mut state = self
            .paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((other, (_, held))) = state
            .entries
            .iter()
            .find(|(other, _)| overlaps(other, &path))
        {
            return Err(WorktreeError::InUse(format!(
                "{} {}",
                other.display(),
                held.verb()
            )));
        }
        let id = state.next;
        state.next = state.next.wrapping_add(1);
        state.entries.insert(path.clone(), (id, use_));
        Ok(PathReservation {
            owner: self.clone(),
            path,
            id,
        })
    }

    #[cfg(feature = "testing")]
    pub(crate) fn prefer_next_task_id(&self, task_id: &str) {
        *self.task_id_hold.lock().expect("task id hold") = Some(task_id.to_owned());
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_source(&self) -> Arc<crate::WorktreeCreationHold> {
        let hold = Arc::new(crate::WorktreeCreationHold::default());
        *self.source_hold.lock().expect("source hold") = Some(hold.clone());
        hold
    }

    #[cfg(feature = "testing")]
    async fn wait_for_source_hold(&self) {
        let hold = self.source_hold.lock().expect("source hold").take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_creation(&self) -> Arc<crate::WorktreeCreationHold> {
        hold_creation(&self.creation_hold)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_creation_check(&self) -> Arc<crate::WorktreeCreationHold> {
        hold_creation(&self.creation_check_hold)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_rollback(&self) -> Arc<crate::WorktreeCreationHold> {
        hold_creation(&self.rollback_hold)
    }

    #[cfg(feature = "testing")]
    fn preferred_task_id(&self) -> Option<String> {
        self.task_id_hold.lock().expect("task id hold").take()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_handoff(&self) -> Arc<crate::WorktreeCreationHold> {
        hold_creation(&self.handoff_hold)
    }

    #[cfg(feature = "testing")]
    async fn wait_for_handoff_hold(&self, caller: &CancellationToken) {
        let hold = self.handoff_hold.lock().expect("creation hold").take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
            if hold.abandon.load(std::sync::atomic::Ordering::Acquire) {
                caller.cancel();
            }
        }
    }

    pub async fn create<T, E, F>(
        self: &Arc<Self>,
        source: PathBuf,
        base: Option<String>,
        branch: Option<String>,
        start: F,
    ) -> Result<Creation<T>, CreateError<E>>
    where
        T: CreationOutcome,
        E: Send + 'static,
        F: FnOnce(CreatedWorktree) -> BoxFuture<'static, Result<T, E>> + Send + 'static,
    {
        let caller = CancellationToken::new();
        let lifetime = CallerLifetime {
            token: caller.clone(),
        };
        let owner = self.clone();
        let result = tokio::spawn(async move {
            owner
                .create_inner(source, base, branch, caller, start)
                .await
        })
        .await
        .map_err(|error| {
            CreateError::Worktree(WorktreeError::Store(format!(
                "the worktree creation task failed: {error}"
            )))
        })?;
        drop(lifetime);
        result
    }

    async fn create_inner<T, E, F>(
        self: Arc<Self>,
        source: PathBuf,
        base: Option<String>,
        branch: Option<String>,
        caller: CancellationToken,
        start: F,
    ) -> Result<Creation<T>, CreateError<E>>
    where
        T: CreationOutcome,
        E: Send + 'static,
        F: FnOnce(CreatedWorktree) -> BoxFuture<'static, Result<T, E>> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let mut start = Some(start);
        let source = existing_directory(&source).await?;
        let bare = self
            .git(&source, &["rev-parse", "--is-bare-repository"], &cancel)
            .await?;
        if bare.trim() == "true" {
            return Err(CreateError::Worktree(WorktreeError::Unavailable(
                "a bare repository has no worktree to start from".into(),
            )));
        }
        let top = PathBuf::from(
            self.git(&source, &["rev-parse", "--show-toplevel"], &cancel)
                .await?
                .trim(),
        );
        let top = canonical(top).await?;
        let source = canonical(source).await?;
        if !source.starts_with(&top) {
            return Err(CreateError::Worktree(WorktreeError::Unavailable(
                "the workspace is outside its Git worktree".into(),
            )));
        }
        let repository = PathBuf::from(
            self.git(
                &source,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                &cancel,
            )
            .await?
            .trim(),
        );
        let repository = canonical(repository).await?;
        let base = base.as_deref().unwrap_or("HEAD");
        let base = self
            .git(&top, &["rev-parse", "--verify", base], &cancel)
            .await?
            .trim()
            .to_owned();
        let relative = source
            .strip_prefix(&top)
            .map_err(|_| WorktreeError::Unavailable("the workspace left its Git root".into()))?
            .to_path_buf();
        let repo_name = top
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| WorktreeError::Unavailable("the repository has no name".into()))?
            .to_owned();
        tokio::fs::create_dir_all(&self.root)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        let root = canonical(self.root.clone()).await?;

        let mut last = None;
        for _ in 0..ALLOCATION_ATTEMPTS {
            if caller.is_cancelled() {
                return Err(CreateError::Worktree(WorktreeError::Interrupted(
                    "the caller left the worktree creation".into(),
                )));
            }
            #[cfg(feature = "testing")]
            let task_id = self.preferred_task_id().unwrap_or_else(task_id);
            #[cfg(not(feature = "testing"))]
            let task_id = task_id();
            let directory = root.join(&task_id).join(&repo_name);
            if tokio::fs::try_exists(&directory)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?
            {
                last = Some(WorktreeError::Invalid(
                    "the task id directory is already taken".into(),
                ));
                continue;
            }
            #[cfg(feature = "testing")]
            wait_creation_hold(&self.creation_check_hold).await;
            let _creating = match self.reserve_path(directory.clone(), PathUse::Creating) {
                Ok(creating) => creating,
                Err(error) => {
                    last = Some(error);
                    continue;
                }
            };
            #[cfg(feature = "testing")]
            wait_creation_hold(&self.creation_hold).await;
            let branch_name = match &branch {
                Some(branch) => branch.clone(),
                None => format!("dim/{task_id}"),
            };
            if self.branch_exists(&top, &branch_name, &cancel).await? {
                if branch.is_some() {
                    return Err(CreateError::Worktree(WorktreeError::BranchExists(
                        branch_name,
                    )));
                }
                last = Some(WorktreeError::BranchExists(branch_name));
                continue;
            }
            let Some(parent) = directory.parent() else {
                return Err(CreateError::Worktree(WorktreeError::Invalid(
                    "the worktree has no parent".into(),
                )));
            };
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?;
            let directory_text = directory
                .to_str()
                .ok_or_else(|| WorktreeError::Invalid("the worktree path is not UTF-8".into()))?
                .to_owned();
            let added = git(
                &top,
                &[
                    "worktree",
                    "add",
                    "-b",
                    &branch_name,
                    &directory_text,
                    &base,
                ],
                &cancel,
                GIT_WRITE_TIMEOUT,
            )
            .await;
            if let Err(error) = added {
                last = Some(error);
                if let Some(parent) = directory.parent() {
                    let _ = tokio::fs::remove_dir(parent).await;
                }
                continue;
            }
            let guard = CreationGuard::armed(
                self.clone(),
                repository.clone(),
                directory.clone(),
                branch_name.clone(),
                _creating,
            );
            let root_dir = match canonical(directory.clone()).await {
                Ok(root_dir) => root_dir,
                Err(error) => {
                    if let Some(rollback) = guard.rollback()
                        && let Err(join) = rollback.await
                    {
                        tracing::warn!(%join, "the worktree rollback task failed");
                    }
                    return Err(CreateError::Worktree(error));
                }
            };
            let subtree = match checked_subtree(&root_dir, &relative).await {
                Ok(subtree) => subtree,
                Err(error) => {
                    if let Some(rollback) = guard.rollback()
                        && let Err(join) = rollback.await
                    {
                        tracing::warn!(%join, "the worktree rollback task failed");
                    }
                    return Err(CreateError::Worktree(error));
                }
            };
            let created = CreatedWorktree {
                task_id,
                prepared: PreparedWorktree {
                    directory: WorktreeDirectory {
                        repository,
                        root: root_dir,
                    },
                    subtree,
                    source: source.clone(),
                },
                branch: branch_name,
                base,
            };
            if caller.is_cancelled() {
                if let Some(rollback) = guard.rollback()
                    && let Err(join) = rollback.await
                {
                    tracing::warn!(%join, "the worktree rollback task failed");
                }
                return Err(CreateError::Worktree(WorktreeError::Interrupted(
                    "the caller left the worktree creation".into(),
                )));
            }
            let start = start.take().expect("a creation starts once");
            return match start(created.clone()).await {
                Ok(started) => {
                    #[cfg(feature = "testing")]
                    self.wait_for_handoff_hold(&caller).await;
                    if !caller.is_cancelled() {
                        return Ok(Creation {
                            pending: Some(PendingCreation {
                                worktree: created,
                                value: started,
                                guard,
                            }),
                        });
                    }
                    started.discard().await;
                    if let Some(rollback) = guard.rollback()
                        && let Err(join) = rollback.await
                    {
                        tracing::warn!(
                            task_id = %created.task_id,
                            %join,
                            "the abandoned worktree rollback task failed"
                        );
                    }
                    Err(CreateError::Worktree(WorktreeError::Interrupted(
                        "the caller left the worktree creation".into(),
                    )))
                }
                Err(error) => {
                    if let Some(rollback) = guard.rollback()
                        && let Err(join) = rollback.await
                    {
                        tracing::warn!(
                            task_id = %created.task_id,
                            %join,
                            "the failed worktree rollback task failed"
                        );
                    }
                    Err(CreateError::Start(error))
                }
            };
        }
        Err(CreateError::Worktree(last.unwrap_or_else(|| {
            WorktreeError::Invalid("no task id was free".into())
        })))
    }

    async fn rollback_add(
        &self,
        repository: &Path,
        root: &Path,
        branch: &str,
    ) -> Result<(), WorktreeError> {
        #[cfg(feature = "testing")]
        wait_creation_hold(&self.rollback_hold).await;
        let directory = WorktreeDirectory {
            repository: repository.to_owned(),
            root: root.to_owned(),
        };
        let repository = directory.repository.clone();
        let branch = branch.to_owned();
        let remove = move |root: PathBuf| -> BoxFuture<'static, Result<(), WorktreeError>> {
            Box::pin(async move {
                let text = root.to_str().ok_or_else(|| {
                    WorktreeError::Invalid("the worktree path is not UTF-8".into())
                })?;
                let cancel = CancellationToken::new();
                git(
                    &repository,
                    &["worktree", "remove", text],
                    &cancel,
                    GIT_WRITE_TIMEOUT,
                )
                .await?;
                if let Some(parent) = root.parent() {
                    let _ = tokio::fs::remove_dir(parent).await;
                }
                if let Err(error) = git(
                    &repository,
                    &["branch", "-D", &branch],
                    &cancel,
                    GIT_WRITE_TIMEOUT,
                )
                .await
                {
                    tracing::warn!(
                        root = %root.display(),
                        branch,
                        error = error.message(),
                        "a rolled-back worktree kept its branch"
                    );
                }
                Ok(())
            })
        };
        match self.sessions.remove_worktree_with(directory, remove).await {
            Ok(_) => Ok(()),
            Err(RemovalError::Store(error)) => Err(WorktreeError::from(error)),
            Err(RemovalError::Step(error)) => Err(error),
        }
    }

    pub async fn list(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<WorktreeView>, WorktreeError> {
        let root = match canonical(self.root.clone()).await {
            Ok(root) => root,
            Err(error @ WorktreeError::Store(_)) => {
                if path_exists(&self.root).await? {
                    return Err(error);
                }
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        };
        let records = self
            .sessions
            .worktree_directories()
            .await
            .map_err(WorktreeError::from)?;
        let mut views = Vec::new();
        let mut recorded = Vec::new();
        for record in records {
            let WorktreeDirectoryRecord {
                directory,
                last_used_at_ms,
            } = record;
            if !directory.root.starts_with(&root) {
                continue;
            }
            recorded.push(directory.root.clone());
            let Some(task_id) = directory
                .root
                .parent()
                .and_then(Path::file_name)
                .and_then(OsStr::to_str)
                .map(str::to_owned)
            else {
                continue;
            };
            let sessions = self
                .sessions
                .worktree_usages(directory.clone())
                .await
                .map_err(WorktreeError::from)?
                .into_iter()
                .map(|usage| usage.session_id)
                .collect();
            views.push(
                self.view(
                    &task_id,
                    directory.root.clone(),
                    Some(directory.repository.clone()),
                    last_used_at_ms,
                    sessions,
                    cancel,
                )
                .await,
            );
        }
        let mut entries = match tokio::fs::read_dir(&root).await {
            Ok(mut entries) => {
                let mut names = Vec::new();
                while let Some(entry) = entries
                    .next_entry()
                    .await
                    .map_err(|error| WorktreeError::Store(error.to_string()))?
                {
                    names.push(entry.path());
                }
                names
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(WorktreeError::Store(error.to_string())),
        };
        entries.sort();
        for entry in entries {
            let Some(task_id) = entry.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if !valid_task_id(task_id) {
                continue;
            }
            if !tokio::fs::symlink_metadata(&entry)
                .await
                .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
            {
                continue;
            }
            let Ok(mut children) = tokio::fs::read_dir(&entry).await else {
                continue;
            };
            while let Some(child) = children
                .next_entry()
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?
            {
                if recorded.contains(&child.path()) {
                    continue;
                }
                if !tokio::fs::symlink_metadata(child.path())
                    .await
                    .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                {
                    continue;
                }
                views.push(
                    self.view(task_id, child.path(), None, None, Vec::new(), cancel)
                        .await,
                );
            }
        }
        views.sort_by(|left, right| {
            left.task_id
                .cmp(&right.task_id)
                .then(left.root.cmp(&right.root))
        });
        let listed = views
            .iter()
            .flat_map(|view| view.sessions.iter().cloned())
            .collect::<Vec<_>>();
        if !listed.is_empty() {
            let stop = cancel.clone();
            let origins = self.sessions.worktree_origins(
                &listed,
                Arc::new(move || {
                    let stop = stop.clone();
                    Box::pin(async move {
                        stop.cancelled().await;
                        Ok(())
                    })
                }),
            );
            let origins = match origins.await {
                Ok(origins) => origins,
                Err(AgentError::Cancelled(reason)) => {
                    return Err(WorktreeError::Interrupted(reason));
                }
                Err(error) => return Err(error.into()),
            };
            let mut sources: HashMap<(String, String), &crate::storage::WorktreeOrigin> =
                HashMap::new();
            for origin in &origins {
                let root = origin.root.to_string_lossy().into_owned();
                sources
                    .entry((origin.repository.to_string_lossy().into_owned(), root))
                    .or_insert(origin);
            }
            for view in &mut views {
                let Some(repository) = view.repository.clone() else {
                    continue;
                };
                view.source_cwd = sources
                    .get(&(repository, view.root.clone()))
                    .map(|origin| origin.source.to_string_lossy().into_owned());
            }
        }
        Ok(views)
    }

    pub(crate) async fn session_sources(
        &self,
        sessions: &[String],
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, String)>, WorktreeError> {
        let lookup = async {
            #[cfg(feature = "testing")]
            self.wait_for_source_hold().await;
            canonical(self.root.clone()).await
        };
        let Some(root) = managed_root(lookup, cancel).await? else {
            return Ok(Vec::new());
        };
        let stop = cancel.clone();
        let origins = self.sessions.worktree_origins(
            sessions,
            Arc::new(move || {
                let stop = stop.clone();
                Box::pin(async move {
                    stop.cancelled().await;
                    Ok(())
                })
            }),
        );
        let origins = match origins.await {
            Ok(origins) => origins,
            Err(AgentError::Cancelled(reason)) => return Err(WorktreeError::Interrupted(reason)),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "worktree origins were not read; rows are not enriched"
                );
                return Ok(Vec::new());
            }
        };
        Ok(origins
            .into_iter()
            .filter(|origin| origin.root.starts_with(&root))
            .map(|origin| {
                (
                    origin.session_id,
                    origin.source.to_string_lossy().into_owned(),
                )
            })
            .collect())
    }

    async fn view(
        &self,
        task_id: &str,
        root: PathBuf,
        repository: Option<PathBuf>,
        last_used_at_ms: Option<i64>,
        sessions: Vec<String>,
        cancel: &CancellationToken,
    ) -> WorktreeView {
        let mut view = WorktreeView {
            task_id: task_id.to_owned(),
            repository: repository
                .as_ref()
                .map(|repository| repository.to_string_lossy().into_owned()),
            source_cwd: None,
            root: root.to_string_lossy().into_owned(),
            branch: None,
            head: None,
            dirty: 0,
            untracked: 0,
            last_used_at_ms,
            sessions,
            missing: false,
            git_missing: false,
            unknown: false,
            unregistered: repository.is_none(),
        };
        if view.unregistered {
            return view;
        }
        match path_exists(&root).await {
            Ok(true) => {}
            Ok(false) => {
                view.missing = true;
                return view;
            }
            Err(_) => {
                view.unknown = true;
                return view;
            }
        }
        match git_unregistered(&root, cancel).await {
            Ok(true) => {
                view.git_missing = true;
                return view;
            }
            Ok(false) => {}
            Err(_) => {
                view.unknown = true;
                return view;
            }
        }
        let Ok(branch) = self
            .git(&root, &["rev-parse", "--abbrev-ref", "HEAD"], cancel)
            .await
        else {
            view.unknown = true;
            return view;
        };
        let branch = branch.trim().to_owned();
        view.branch = (branch != "HEAD").then_some(branch);
        if let Ok(head) = self
            .git(&root, &["rev-parse", "--short", "HEAD"], cancel)
            .await
        {
            view.head = Some(head.trim().to_owned());
        }
        if let Ok(status) = self
            .git(&root, &["status", "--porcelain", "--ignored"], cancel)
            .await
        {
            for line in status.lines().filter(|line| !line.is_empty()) {
                if line.starts_with("??") || line.starts_with("!!") {
                    view.untracked += 1;
                } else {
                    view.dirty += 1;
                }
            }
        }
        view
    }

    pub async fn prune_selection(
        &self,
        older_than: Option<Duration>,
        keep: Option<usize>,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<PruneSelection, WorktreeError> {
        let all = self.list(cancel).await?;
        let mut candidates = Vec::new();
        let mut kept = Vec::new();
        for view in all {
            if view.unregistered {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: "unregistered; remove it by task id".into(),
                });
                continue;
            }
            if !view.sessions.is_empty() {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: "a Session still has an association".into(),
                });
                continue;
            }
            if view.unknown {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: "the path could not be inspected; it is not a candidate".into(),
                });
                continue;
            }
            if view.git_missing && !force {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: "the directory is no longer a Git worktree; --force removes it".into(),
                });
                continue;
            }
            let users = self
                .sessions
                .sessions_under_workspace(Path::new(&view.root))
                .await
                .map_err(WorktreeError::from)?;
            if let Some(session) = users.first() {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: format!("Session {session} has its workspace at or under it"),
                });
                continue;
            }
            if !force && (view.dirty > 0 || view.untracked > 0) {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: "uncommitted or untracked content; --force removes it".into(),
                });
                continue;
            }
            if let Some(older_than) = older_than {
                let Some(time) = view.last_used_at_ms else {
                    kept.push(KeptWorktree {
                        worktree: view,
                        reason: "no recorded last use; --older-than cannot select it".into(),
                    });
                    continue;
                };
                let now = dim_agent_runtime::core::unix_millis() as i64;
                if now.saturating_sub(time) < older_than.as_millis() as i64 {
                    kept.push(KeptWorktree {
                        worktree: view,
                        reason: "used more recently than --older-than".into(),
                    });
                    continue;
                }
            }
            candidates.push(view);
        }
        if let Some(keep) = keep {
            candidates.sort_by_key(|view| view.last_used_at_ms.unwrap_or(i64::MIN));
            let keep_from = candidates.len().saturating_sub(keep);
            for view in candidates.drain(keep_from..) {
                kept.push(KeptWorktree {
                    worktree: view,
                    reason: format!("kept by --keep {keep}"),
                });
            }
        }
        Ok(PruneSelection { candidates, kept })
    }

    pub async fn remove(
        self: &Arc<Self>,
        task_id: &str,
        force: bool,
        cancel: &CancellationToken,
    ) -> Result<bool, WorktreeError> {
        if !valid_task_id(task_id) {
            return Err(WorktreeError::Invalid(
                "a task id is six lowercase base32 characters".into(),
            ));
        }
        let root = match canonical(self.root.clone()).await {
            Ok(root) => root,
            Err(WorktreeError::Store(_)) => {
                if !path_exists(&self.root).await? {
                    return Err(WorktreeError::NotFound(format!(
                        "no managed worktree has task id {task_id}"
                    )));
                }
                return Err(WorktreeError::Store(format!(
                    "{} is not a readable managed root",
                    self.root.display()
                )));
            }
            Err(error) => return Err(error),
        };
        let records = self
            .sessions
            .worktree_directories()
            .await
            .map_err(WorktreeError::from)?;
        let record = records.into_iter().find(|record| {
            record.directory.root.starts_with(&root)
                && record
                    .directory
                    .root
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(OsStr::to_str)
                    == Some(task_id)
        });
        let Some(record) = record else {
            return self
                .remove_unregistered(task_id, &root, force, cancel)
                .await;
        };
        check_recorded_root(&record.directory.root, &root).await?;
        let directory = record.directory;
        let _removal = self.reserve_path(directory.root.clone(), PathUse::Removing)?;
        #[cfg(feature = "testing")]
        self.wait_for_recorded_removal_hold().await;
        let repository = directory.repository.clone();
        let sessions = self.sessions.clone();
        let cancel = cancel.clone();
        let removed = sessions
            .remove_worktree_with(directory, move |checked| {
                Box::pin(async move {
                    let exists = path_exists(&checked).await?;
                    if !exists {
                        git(
                            &repository,
                            &["worktree", "prune"],
                            &cancel,
                            GIT_READ_TIMEOUT,
                        )
                        .await?;
                        return Ok(());
                    }
                    let resolved = canonical(checked.clone()).await?;
                    if resolved != checked {
                        return Err(WorktreeError::Invalid(format!(
                            "{} is redirected; refusing to remove it",
                            checked.display()
                        )));
                    }
                    match git_unregistered(&checked, &cancel).await {
                        Ok(true) => {
                            return cleanup_unregistered_root(
                                &repository,
                                &checked,
                                force,
                                &cancel,
                            )
                            .await;
                        }
                        Ok(false) => {}
                        Err(error) => return Err(error),
                    }
                    if !force {
                        let status = git(
                            &checked,
                            &["status", "--porcelain", "--ignored"],
                            &cancel,
                            GIT_READ_TIMEOUT,
                        )
                        .await?;
                        if !status.trim().is_empty() {
                            return Err(WorktreeError::InUse(
                                "the worktree has uncommitted or untracked content".into(),
                            ));
                        }
                    }
                    let root_text = checked.to_string_lossy();
                    let mut args = vec!["worktree", "remove"];
                    if force {
                        args.push("--force");
                    }
                    args.push(root_text.as_ref());
                    git(&repository, &args, &cancel, GIT_WRITE_TIMEOUT).await?;
                    Ok(())
                })
            })
            .await;
        match removed {
            Ok(removed) => Ok(removed),
            Err(RemovalError::Store(error)) => Err(WorktreeError::from(error)),
            Err(RemovalError::Step(error)) => Err(error),
        }
    }

    async fn remove_unregistered(
        self: &Arc<Self>,
        task_id: &str,
        root: &Path,
        force: bool,
        _cancel: &CancellationToken,
    ) -> Result<bool, WorktreeError> {
        let entry = root.join(task_id);
        let _removal = self.reserve_path(entry.clone(), PathUse::Removing)?;
        if !tokio::fs::try_exists(&entry)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?
        {
            return Err(WorktreeError::NotFound(format!(
                "no managed worktree has task id {task_id}"
            )));
        }
        check_unregistered_entry(&entry).await?;
        let sessions = self
            .sessions
            .sessions_under_workspace(&entry)
            .await
            .map_err(WorktreeError::from)?;
        if let Some(session) = sessions.first() {
            return Err(WorktreeError::InUse(format!(
                "Session {session} uses {}",
                entry.display()
            )));
        }
        let empty_children = check_unregistered_children(&entry, root, force).await?;
        #[cfg(feature = "testing")]
        self.wait_for_unregistered_removal_hold().await;
        let managed_root = root.to_path_buf();
        let removed = self
            .sessions
            .remove_unregistered_directory(entry.clone(), move |entry| {
                Box::pin(async move {
                    let checked = async {
                        check_unregistered_entry(&entry).await?;
                        check_unregistered_children(&entry, &managed_root, force).await?;
                        check_unregistered_tree(&entry).await?;
                        remove_checked_entry(&entry, &empty_children, force).await
                    };
                    checked.await.map_err(|error| match error {
                        WorktreeError::InUse(message) => AgentError::InUse(message),
                        error => AgentError::Storage(error.message().to_owned()),
                    })
                })
            })
            .await
            .map_err(WorktreeError::from)?;
        if !removed {
            return Err(WorktreeError::NotFound(format!(
                "no managed worktree has task id {task_id}"
            )));
        }
        Ok(true)
    }

    async fn branch_exists(
        &self,
        repository: &Path,
        branch: &str,
        cancel: &CancellationToken,
    ) -> Result<bool, WorktreeError> {
        let reference = format!("refs/heads/{branch}");
        let status = git_status(
            repository,
            &["show-ref", "--verify", "--quiet", &reference],
            cancel,
        )
        .await?;
        Ok(status == 0)
    }

    async fn git(
        &self,
        cwd: &Path,
        args: &[&str],
        cancel: &CancellationToken,
    ) -> Result<String, WorktreeError> {
        git(cwd, args, cancel, GIT_READ_TIMEOUT).await
    }
}

async fn git(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<String, WorktreeError> {
    let output = git_output(cwd, args, cancel, timeout).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(WorktreeError::Git(if stderr.is_empty() {
            format!("Git {args:?} failed with {}", output.status)
        } else {
            stderr.to_owned()
        }));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| WorktreeError::Git("Git returned non-UTF-8 output".into()))
}

#[cfg(feature = "testing")]
fn hold_creation(
    slot: &std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>,
) -> Arc<crate::WorktreeCreationHold> {
    let hold = Arc::new(crate::WorktreeCreationHold::default());
    *slot.lock().expect("creation hold") = Some(hold.clone());
    hold
}

#[cfg(feature = "testing")]
async fn wait_creation_hold(slot: &std::sync::Mutex<Option<Arc<crate::WorktreeCreationHold>>>) {
    let hold = slot.lock().expect("creation hold").take();
    if let Some(hold) = hold {
        hold.reached.notify_one();
        hold.release.notified().await;
    }
}

async fn git_unregistered(root: &Path, cancel: &CancellationToken) -> Result<bool, WorktreeError> {
    let output = git_output(
        root,
        &["rev-parse", "--show-toplevel"],
        cancel,
        GIT_READ_TIMEOUT,
    )
    .await?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout);
        let toplevel = std::fs::canonicalize(text.trim()).ok();
        return Ok(toplevel.as_deref() != Some(root));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.contains("not a git repository") || stderr.contains("not a work tree") {
        return Ok(true);
    }
    Err(WorktreeError::Git(if stderr.is_empty() {
        format!("Git rev-parse failed with {}", output.status)
    } else {
        stderr.to_owned()
    }))
}

async fn git_status(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
) -> Result<i32, WorktreeError> {
    let output = git_output(cwd, args, cancel, GIT_READ_TIMEOUT).await?;
    Ok(output.status.code().unwrap_or(-1))
}

async fn git_output(
    cwd: &Path,
    args: &[&str],
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<std::process::Output, WorktreeError> {
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    let mut command = tokio::process::Command::new("git");
    command.arg("-C").arg(cwd).args(args).kill_on_drop(true);
    command.env("LC_ALL", "C");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    let output = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(WorktreeError::Interrupted("the operation was interrupted".into()));
        }
        output = tokio::time::timeout(timeout, command.output()) => output,
    };
    match output {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(WorktreeError::Git(format!(
            "Git could not be started: {error}"
        ))),
        Err(_) => Err(WorktreeError::Git(format!("Git {args:?} timed out"))),
    }
}

async fn canonical(path: PathBuf) -> Result<PathBuf, WorktreeError> {
    tokio::fs::canonicalize(&path)
        .await
        .map_err(|error| WorktreeError::Store(format!("{}: {error}", path.display())))
}

async fn path_exists(path: &Path) -> Result<bool, WorktreeError> {
    match tokio::fs::try_exists(path).await {
        Ok(exists) => Ok(exists),
        Err(error) => Err(WorktreeError::Store(format!("{}: {error}", path.display()))),
    }
}

async fn entry_exists(path: &Path) -> Result<bool, WorktreeError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(WorktreeError::Store(format!("{}: {error}", path.display()))),
    }
}

async fn check_recorded_root(root: &Path, managed: &Path) -> Result<(), WorktreeError> {
    match tokio::fs::symlink_metadata(root).await {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(WorktreeError::InUse(format!(
                    "{} is not a plain directory",
                    root.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WorktreeError::Store(format!("{}: {error}", root.display())));
        }
    }
    let resolved = canonical(root.to_path_buf()).await?;
    if resolved != root || !resolved.starts_with(managed) {
        return Err(WorktreeError::InUse(format!(
            "{} resolves outside the managed root",
            root.display()
        )));
    }
    Ok(())
}

async fn checked_subtree(root: &Path, relative: &Path) -> Result<PathBuf, WorktreeError> {
    let mut current = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return Err(WorktreeError::Invalid(
                "the source workspace does not map to a relative subtree".into(),
            ));
        };
        current.push(part);
        let metadata = tokio::fs::symlink_metadata(&current)
            .await
            .map_err(|error| WorktreeError::Store(format!("{}: {error}", current.display())))?;
        if metadata.file_type().is_symlink() {
            return Err(WorktreeError::Invalid(format!(
                "{} is a symlink; the Session subtree cannot be redirected",
                current.display()
            )));
        }
    }
    let subtree = canonical(current).await?;
    let root = canonical(root.to_path_buf()).await?;
    let expected = root.join(relative);
    if subtree != expected {
        return Err(WorktreeError::Invalid(
            "the Session subtree does not resolve inside the worktree root".into(),
        ));
    }
    Ok(subtree)
}

async fn check_unregistered_entry(entry: &Path) -> Result<(), WorktreeError> {
    match tokio::fs::symlink_metadata(entry).await {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(WorktreeError::InUse(format!(
                "{} is not a plain directory under the managed root",
                entry.display()
            )));
        }
        Err(error) => return Err(WorktreeError::Store(error.to_string())),
    }
    if entry_exists(&entry.join(".git")).await? {
        return Err(WorktreeError::InUse(format!(
            "{} has a .git entry; run git worktree remove on it",
            entry.display()
        )));
    }
    Ok(())
}

async fn check_unregistered_children(
    entry: &Path,
    root: &Path,
    force: bool,
) -> Result<Vec<PathBuf>, WorktreeError> {
    let mut empty_children = Vec::new();
    let mut children = tokio::fs::read_dir(entry)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    while let Some(child) = children
        .next_entry()
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?
    {
        let path = child.path();
        let metadata = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            if force {
                continue;
            }
            return Err(WorktreeError::InUse(format!(
                "{} is content in an unregistered directory; --force removes it",
                path.display()
            )));
        }
        let resolved = canonical(path.clone()).await?;
        if resolved != path || !resolved.starts_with(root) {
            return Err(WorktreeError::InUse(format!(
                "{} resolves outside the managed root",
                path.display()
            )));
        }
        if entry_exists(&path.join(".git")).await? {
            return Err(WorktreeError::InUse(format!(
                "{} is a Git worktree with no record; inspect it before deleting",
                path.display()
            )));
        }
        if !force {
            let mut empty = tokio::fs::read_dir(&path)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?;
            if empty
                .next_entry()
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?
                .is_some()
            {
                return Err(WorktreeError::InUse(format!(
                    "{} is not empty; --force removes it",
                    path.display()
                )));
            }
            empty_children.push(path);
        }
    }
    Ok(empty_children)
}

async fn check_unregistered_tree(entry: &Path) -> Result<(), WorktreeError> {
    let mut pending = vec![entry.to_path_buf()];
    while let Some(directory) = pending.pop() {
        if entry_exists(&directory.join(".git")).await? {
            return Err(WorktreeError::InUse(format!(
                "{} has a .git entry; run git worktree remove on it",
                directory.display()
            )));
        }
        let mut children = tokio::fs::read_dir(&directory)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
        while let Some(child) = children
            .next_entry()
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?
        {
            let path = child.path();
            let metadata = tokio::fs::symlink_metadata(&path)
                .await
                .map_err(|error| WorktreeError::Store(error.to_string()))?;
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

async fn remove_checked_entry(
    entry: &Path,
    empty_children: &[PathBuf],
    force: bool,
) -> Result<(), WorktreeError> {
    if force {
        return tokio::fs::remove_dir_all(entry)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()));
    }
    let entry = entry.to_path_buf();
    let children = empty_children.to_vec();
    tokio::task::spawn_blocking(move || remove_empty_directories(&entry, &children))
        .await
        .map_err(|error| WorktreeError::Store(format!("the removal task failed: {error}")))?
}

#[cfg(unix)]
fn remove_empty_directories(entry: &Path, empty_children: &[PathBuf]) -> Result<(), WorktreeError> {
    let directory = open_plain_directory(entry)?;
    for child in empty_children {
        let name = child.file_name().ok_or_else(|| {
            WorktreeError::InUse(format!("{} is not a directory entry", child.display()))
        })?;
        remove_entry(&directory, name, child)?;
    }
    let parent = entry
        .parent()
        .ok_or_else(|| WorktreeError::InUse(format!("{} has no parent", entry.display())))?;
    let parent = open_plain_directory(parent)?;
    let name = entry.file_name().ok_or_else(|| {
        WorktreeError::InUse(format!("{} is not a directory entry", entry.display()))
    })?;
    remove_entry(&parent, name, entry)
}

#[cfg(unix)]
fn open_plain_directory(path: &Path) -> Result<std::fs::File, WorktreeError> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => {
                WorktreeError::InUse(format!("{} is not a plain directory", path.display()))
            }
            _ => WorktreeError::Store(format!("{}: {error}", path.display())),
        })
}

#[cfg(unix)]
fn remove_entry(directory: &std::fs::File, name: &OsStr, path: &Path) -> Result<(), WorktreeError> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| WorktreeError::InUse(format!("{} is not a directory name", path.display())))?;
    // SAFETY: `directory` is an open handle for the call and `name` is a live
    // NUL-terminated string.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    Err(match error.raw_os_error() {
        Some(libc::ENOTEMPTY | libc::EEXIST) => WorktreeError::InUse(format!(
            "{} is not empty; --force removes it",
            path.display()
        )),
        Some(libc::ENOTDIR | libc::ELOOP) => {
            WorktreeError::InUse(format!("{} is not a plain directory", path.display()))
        }
        _ => WorktreeError::Store(format!("{}: {error}", path.display())),
    })
}

#[cfg(not(unix))]
fn remove_empty_directories(
    entry: &Path,
    _empty_children: &[PathBuf],
) -> Result<(), WorktreeError> {
    Err(WorktreeError::InUse(format!(
        "{} is an unregistered directory; --force removes it on this platform",
        entry.display()
    )))
}

async fn cleanup_unregistered_root(
    repository: &Path,
    root: &Path,
    force: bool,
    cancel: &CancellationToken,
) -> Result<(), WorktreeError> {
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    let resolved = tokio::fs::canonicalize(root)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    if resolved != root {
        return Err(WorktreeError::Invalid(format!(
            "{} is redirected; refusing to remove it",
            root.display()
        )));
    }
    let mut entries = tokio::fs::read_dir(root)
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?;
    let empty = entries
        .next_entry()
        .await
        .map_err(|error| WorktreeError::Store(error.to_string()))?
        .is_none();
    if !empty && !force {
        return Err(WorktreeError::InUse(format!(
            "{} is no longer a Git worktree and is not empty; --force removes it",
            root.display()
        )));
    }
    if cancel.is_cancelled() {
        return Err(WorktreeError::Interrupted(
            "the operation was interrupted".into(),
        ));
    }
    git(repository, &["worktree", "prune"], cancel, GIT_READ_TIMEOUT).await?;
    if !empty {
        tokio::fs::remove_dir_all(root)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
    } else {
        tokio::fs::remove_dir(root)
            .await
            .map_err(|error| WorktreeError::Store(error.to_string()))?;
    }
    Ok(())
}

async fn existing_directory(path: &Path) -> Result<PathBuf, WorktreeError> {
    let mut path = path;
    loop {
        match tokio::fs::metadata(path).await {
            Ok(metadata) if metadata.is_dir() => return Ok(path.to_path_buf()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(WorktreeError::Store(error.to_string())),
        }
        path = path
            .parent()
            .ok_or_else(|| WorktreeError::Invalid("the workspace does not exist".into()))?;
    }
}

fn task_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let bits = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    (0..6)
        .map(|index| ALPHABET[((bits >> (5 * (5 - index))) & 0x1f) as usize] as char)
        .collect()
}

fn overlaps(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

fn valid_task_id(task_id: &str) -> bool {
    task_id.len() == 6
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || (b'2'..=b'7').contains(&byte))
        && Path::new(task_id)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWorktreeReply {
    pub task_id: String,
    pub root: String,
    pub cwd: String,
    pub repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<String>,
    pub base: String,
    pub branch: String,
}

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

struct FaceOutcome {
    reply: CreatedWorktreeReply,
    result: serde_json::Value,
    discard: Option<Reference>,
}

impl CreationOutcome for FaceOutcome {
    fn discard(self) -> BoxFuture<'static, ()> {
        let Some(discard) = self.discard else {
            return Box::pin(async {});
        };
        Box::pin(async move {
            match discard.call_async(BridgeValue::List(Vec::new())).await {
                Ok(BridgeValue::Reference(reference)) if reference.is_future() => {
                    if let Err(error) = reference.wait_async().await {
                        tracing::warn!(%error, "the create callback's discard failed");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "the create callback's discard could not start");
                }
            }
        })
    }
}

async fn start_result(
    value: BridgeValue,
) -> Result<(serde_json::Value, Option<Reference>), BridgeError> {
    async fn settle(value: BridgeValue) -> Result<serde_json::Value, BridgeError> {
        let value = match value {
            BridgeValue::Reference(reference) if reference.is_future() => {
                reference.wait_async().await?
            }
            value => value,
        };
        value.json()
    }
    let value = match value {
        BridgeValue::List(mut values) if values.len() == 1 => values.remove(0),
        value => value,
    };
    match value {
        BridgeValue::Record(mut fields) => {
            let discard = fields
                .remove("discard")
                .map(BridgeValue::reference)
                .transpose()?;
            let result = fields
                .remove("result")
                .ok_or_else(|| BridgeError::value("the start callback must return {result}"))?;
            Ok((settle(result).await?, discard))
        }
        BridgeValue::Data(serde_json::Value::Object(mut fields)) => {
            let result = fields
                .remove("result")
                .ok_or_else(|| BridgeError::value("the start callback must return {result}"))?;
            Ok((result, None))
        }
        BridgeValue::Reference(reference) if reference.is_object() => {
            let result = settle(reference.get("result")?).await?;
            let discard = match reference.get("discard") {
                Ok(BridgeValue::Reference(discard)) if discard.is_function() => Some(discard),
                Ok(_) | Err(_) => None,
            };
            Ok((result, discard))
        }
        _ => Err(BridgeError::value(
            "the start callback must return {result}",
        )),
    }
}

struct WorktreeFace(Arc<ManagedWorktrees>);

fn worktree_failure(error: WorktreeError) -> rutis_bridge::session::Error {
    rutis_bridge::exports::failure(
        "WorktreeError",
        error.code(),
        error.message().to_owned(),
        None,
    )
}

impl HostDispatch for WorktreeFace {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "create":"async", "list":"async",
            "pruneSelection":"async", "remove":"async"
        }))
    }
    fn invoke(&self, method: &str, args: BridgeValue) -> rutis_bridge::session::Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Create {
            source: String,
            base: Option<String>,
            branch: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Empty {}
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct PruneSelection {
            older_than_ms: Option<u64>,
            keep: Option<usize>,
            force: bool,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Remove {
            task_id: String,
            force: bool,
        }
        if method == "create" {
            let mut args = args.list()?.into_iter();
            let request = args
                .next()
                .ok_or_else(|| BridgeError::value("missing create request"))?
                .json()?;
            if !request.is_object() {
                return Err(BridgeError::value("Expected one request object"));
            }
            let request: Create = serde_json::from_value(request)
                .map_err(|error| BridgeError::value(error.to_string()))?;
            let start = args
                .next()
                .ok_or_else(|| BridgeError::value("missing start callback"))?
                .reference()?;
            if args.next().is_some() {
                return Err(BridgeError::value("unexpected create argument"));
            }
            let owner = self.0.clone();
            let call = async move {
                let start = move |created: CreatedWorktree| -> BoxFuture<
                    'static,
                    Result<FaceOutcome, BridgeError>,
                > {
                    Box::pin(async move {
                        let reply = created.reply();
                        let argument: BridgeValue = serde_json::to_value(&reply)
                            .map_err(|error| BridgeError::value(error.to_string()))?
                            .into();
                        let value = start.call_async(BridgeValue::List(vec![argument])).await?;
                        let value = match value {
                            BridgeValue::Reference(reference) if reference.is_future() => {
                                reference.wait_async().await?
                            }
                            value => value,
                        };
                        let (result, discard) = start_result(value).await?;
                        Ok(FaceOutcome {
                            reply,
                            result,
                            discard,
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
                        Ok(BridgeValue::from(serde_json::json!({
                            "worktree": outcome.reply,
                            "result": outcome.result,
                        })))
                    }
                    Err(CreateError::Worktree(error)) => Err(worktree_failure(error)),
                    Err(CreateError::Start(error)) => Err(error),
                }
            };
            return Ok(BridgeValue::cancellable_future(call));
        }
        let request = args.json()?;
        let [object] = serde_json::from_value::<[serde_json::Value; 1]>(request)
            .map_err(|error| BridgeError::value(error.to_string()))?;
        if !object.is_object() {
            return Err(BridgeError::value("Expected one request object"));
        }
        let owner = self.0.clone();
        let cancellable = method == "list" || method == "pruneSelection";
        let method = method.to_owned();
        let call = async move {
            let result: Result<serde_json::Value, WorktreeError> = async {
                match method.as_str() {
                    "list" => {
                        let _: Empty = serde_json::from_value(object)
                            .map_err(|error| WorktreeError::Invalid(error.to_string()))?;
                        let worktrees = owner.list(&CancellationToken::new()).await?;
                        Ok(serde_json::json!({"worktrees":worktrees}))
                    }
                    "pruneSelection" => {
                        let p: PruneSelection = serde_json::from_value(object)
                            .map_err(|error| WorktreeError::Invalid(error.to_string()))?;
                        if p.older_than_ms.is_some() == p.keep.is_some() {
                            return Err(WorktreeError::Invalid(
                                "exactly one of olderThanMs or keep is required".into(),
                            ));
                        }
                        let selection = owner
                            .prune_selection(
                                p.older_than_ms.map(Duration::from_millis),
                                p.keep,
                                p.force,
                                &CancellationToken::new(),
                            )
                            .await?;
                        Ok(serde_json::to_value(selection)
                            .map_err(|error| WorktreeError::Store(error.to_string()))?)
                    }
                    "remove" => {
                        let p: Remove = serde_json::from_value(object)
                            .map_err(|error| WorktreeError::Invalid(error.to_string()))?;
                        let removed = owner
                            .remove(&p.task_id, p.force, &CancellationToken::new())
                            .await?;
                        Ok(serde_json::json!({"removed":removed}))
                    }
                    other => Err(WorktreeError::Invalid(format!("unknown method {other}"))),
                }
            }
            .await;
            result.map(BridgeValue::from).map_err(worktree_failure)
        };
        Ok(if cancellable {
            BridgeValue::cancellable_future(call)
        } else {
            BridgeValue::future(call)
        })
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
            ctx.provide_at(
                host_key("managedWorktrees"),
                Arc::new(WorktreeFace(managed.clone())) as Arc<dyn HostDispatch>,
            )?;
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
struct ListParams {}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveParams {
    task_id: String,
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PruneParams {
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
struct ListReply {
    worktrees: Vec<WorktreeView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoveReply {
    removed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PruneReply {
    candidates: Vec<WorktreeView>,
    kept: Vec<KeptWorktree>,
    removed: Vec<String>,
    failed: Vec<PruneFailure>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PruneFailure {
    task_id: String,
    code: String,
    message: String,
}

fn parse_duration(text: &str) -> Result<Duration, RpcError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("dim-worktrees-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn content_that_appears_after_the_check_is_not_deleted() {
        let entry = scratch("late-content");
        std::fs::write(entry.join("late.txt"), "keep").unwrap();
        let error = remove_checked_entry(&entry, &[], false)
            .await
            .expect_err("a file present after the check must refuse the removal");
        assert!(
            matches!(&error, WorktreeError::InUse(message) if message.contains("not empty")),
            "{error:?}"
        );
        assert_eq!(
            std::fs::read_to_string(entry.join("late.txt")).unwrap(),
            "keep"
        );
        std::fs::remove_dir_all(&entry).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_swapped_task_directory_does_not_redirect_the_removal() {
        let base = scratch("swapped-entry");
        let entry = base.join("aaaaaa");
        let victim = base.join("victim");
        std::fs::create_dir_all(entry.join("repo")).unwrap();
        std::fs::create_dir_all(victim.join("repo")).unwrap();
        let children = vec![entry.join("repo")];
        std::fs::rename(&entry, base.join("moved")).unwrap();
        std::os::unix::fs::symlink(&victim, &entry).unwrap();
        let error = remove_checked_entry(&entry, &children, false)
            .await
            .expect_err("a redirected task directory must refuse the removal");
        assert!(
            matches!(&error, WorktreeError::InUse(message) if message.contains("not a plain directory")),
            "{error:?}"
        );
        assert!(victim.join("repo").is_dir());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_swapped_child_does_not_redirect_the_removal() {
        let base = scratch("swapped-child");
        let entry = base.join("aaaaaa");
        let victim = base.join("victim");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::create_dir_all(victim.join("repo")).unwrap();
        let children = vec![entry.join("repo")];
        std::os::unix::fs::symlink(victim.join("repo"), entry.join("repo")).unwrap();
        let error = remove_checked_entry(&entry, &children, false)
            .await
            .expect_err("a redirected child must refuse the removal");
        assert!(
            matches!(&error, WorktreeError::InUse(message) if message.contains("not a plain directory")),
            "{error:?}"
        );
        assert!(victim.join("repo").is_dir());
        assert!(entry.is_dir());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn content_that_appears_in_a_checked_child_is_not_deleted() {
        let entry = scratch("late-child");
        let child = entry.join("repo");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("late.txt"), "keep").unwrap();
        let error = remove_checked_entry(&entry, std::slice::from_ref(&child), false)
            .await
            .expect_err("content in a checked child must refuse the removal");
        assert!(matches!(&error, WorktreeError::InUse(_)), "{error:?}");
        assert_eq!(
            std::fs::read_to_string(child.join("late.txt")).unwrap(),
            "keep"
        );
        assert!(child.is_dir());
        std::fs::remove_dir_all(&entry).unwrap();
    }

    #[tokio::test]
    async fn a_cancelled_root_lookup_reports_interruption_instead_of_falling_back() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = managed_root(
            async { Err::<PathBuf, _>(WorktreeError::Store("unavailable".into())) },
            &cancel,
        )
        .await;
        assert!(matches!(result, Err(WorktreeError::Interrupted(_))));
    }

    #[tokio::test]
    async fn an_active_root_lookup_falls_back_when_the_root_is_unavailable() {
        let result = managed_root(
            async { Err::<PathBuf, _>(WorktreeError::Store("unavailable".into())) },
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(result.unwrap(), None);
    }

    #[tokio::test]
    async fn a_pending_root_lookup_is_abandoned_on_cancellation() {
        let cancel = CancellationToken::new();
        let later = cancel.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            later.cancel();
        });
        let result = managed_root(std::future::pending(), &cancel).await;
        assert!(matches!(result, Err(WorktreeError::Interrupted(_))));
    }
}
