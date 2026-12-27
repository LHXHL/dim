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
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

mod face;
mod git_cleanup;
mod guards;
#[cfg(test)]
mod tests;
pub use dim_agent_capabilities::CreatedWorktreeReply;
pub use face::ManagedWorktreesPlugin;
use git_cleanup::*;
use guards::*;
pub use guards::{
    CreateError, CreatedWorktree, Creation, CreationOutcome, KeptWorktree, PruneSelection,
    WorktreeError, WorktreeView,
};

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
