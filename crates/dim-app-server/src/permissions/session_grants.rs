use crate::agents::external_agents::{EXTERNAL_DRIVER_BINDING_KEY, ExternalDriverBinding};
use crate::storage::SessionStore;
use dim_agent_capabilities::{
    environment::{LOCAL_TARGET, SessionEnvironments},
    file_storage::FileStorage,
    host_platform::{
        self, HostPlatform, SensitiveDenylist, is_protected_product_home_grant_write,
        protected_workspace_paths,
    },
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
    permission::session_grants::{
        BoundGrantTarget, GrantRemovalTargets, PersistSessionGrant, ReadSessionGrants,
        SessionGrantStore, SessionGrants, resolve_grant_path_with_home,
        resolve_grant_removal_targets, select_grant_removal_target,
    },
    prompt::sources::{ENVIRONMENT, environments_update},
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{AgentBuilder, LineCall, Names, SessionScope};
use dim_agent_types::grant::{GrantKind, GrantMode, GrantScope, SessionGrant};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

#[cfg(feature = "testing")]
pub mod testing;

pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(
        dim_agent_runtime::Feature::new("SessionGrants").session("SessionGrants", |names| {
            Ok(Box::new(SessionGrantsPlugin::new(names)?))
        }),
    );
}

const READ_LIMIT: Duration = Duration::from_secs(2);

type Directory = (PathBuf, PathBuf);

#[derive(Clone)]
struct DirectoryCheck {
    deadline: Instant,
    result: watch::Receiver<bool>,
}

#[derive(Default)]
pub(crate) struct AdditionalDirectories {
    pub(crate) roots: Mutex<Vec<Directory>>,
    checking: Mutex<HashMap<Directory, DirectoryCheck>>,
    replacements: tokio::sync::Mutex<()>,
}

impl AdditionalDirectories {
    async fn check(
        self: &Arc<Self>,
        entry: &Directory,
        protected: &Arc<SensitiveDenylist>,
        files: &Arc<FileStorage>,
        deadline: Instant,
    ) -> bool {
        if Instant::now() >= deadline {
            return false;
        }
        let mut check = self
            .checking
            .lock()
            .unwrap()
            .entry(entry.clone())
            .or_insert_with(|| {
                let (tx, result) = watch::channel(false);
                let owner = Arc::downgrade(self);
                let entry = entry.clone();
                let protected = protected.clone();
                let files = files.clone();
                tokio::spawn(async move {
                    #[cfg(feature = "testing")]
                    if let Some(gate) = testing::arrive(&format!("read:{}", entry.0.display())) {
                        gate.pause().await;
                    }
                    let valid = StoreGrants::resolve(&entry.0, &protected, &files)
                        .await
                        .is_ok_and(|now| now == entry.1);
                    if let Some(owner) = owner.upgrade() {
                        owner.checking.lock().unwrap().remove(&entry);
                    }
                    let _ = tx.send(valid && Instant::now() < deadline);
                });
                DirectoryCheck { deadline, result }
            })
            .clone();
        if Instant::now() >= check.deadline {
            return false;
        }
        matches!(
            timeout_at(check.deadline.min(deadline), check.result.changed()).await,
            Ok(Ok(()))
        ) && *check.result.borrow()
    }
}

fn directory_check_failed(_: tokio::task::JoinError) -> RpcError {
    RpcError::app(
        -32000,
        "directory_validation_failed",
        "Directory check failed",
    )
}

pub(crate) async fn validate_directories(
    ctx: &Ctx,
    external: bool,
    cwd: PathBuf,
    paths: Vec<PathBuf>,
) -> Result<Vec<Directory>, RpcError> {
    if external {
        return Err(RpcError::invalid(
            "External agent Sessions do not support additional directories",
        ));
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let platform = ctx.get::<HostPlatform>().ok_or_else(RpcError::reloading)?;
        let files = ctx.get::<FileStorage>().ok_or_else(RpcError::reloading)?;
        let protected = protected_workspace_paths(&platform).await;
        let cwd = tokio::task::spawn_blocking(move || canonical_write_root_key(cwd))
            .await
            .map_err(directory_check_failed)?;
        let mut seen = std::collections::HashSet::from([cwd]);
        let mut next = Vec::new();
        for path in paths {
            #[cfg(feature = "testing")]
            if let Some(gate) = path.to_str().and_then(testing::arrive) {
                gate.pause().await;
            }
            let root = StoreGrants::resolve(&path, &protected, &files).await?;
            if seen.insert(normalize_write_root_key(&root)) {
                next.push((path, root));
            }
        }
        next.sort_unstable_by(|(_, a), (_, b)| a.cmp(b));
        Ok(next)
    })
    .await
    .map_err(|_| {
        RpcError::app(
            -32000,
            "directory_timeout",
            "Additional directory did not respond. Try again.",
        )
    })?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceDirectories {
    #[serde(rename = "sessionId")]
    _session_id: String,
    directories: Vec<PathBuf>,
}

struct StoreGrants {
    external: bool,
    additional: Arc<AdditionalDirectories>,
    tree: Option<Key<TimelineTree>>,
    scope: Arc<SessionScope>,
    platform: Option<Arc<HostPlatform>>,
    directory: std::sync::Weak<crate::agents::AgentDirectory>,
    ctx: Ctx,
    environments: Option<Key<SessionEnvironments>>,
    store: Arc<SessionStore>,
    session_id: String,
    fallback_workspace: PathBuf,
}
impl StoreGrants {
    fn local_cwd(&self) -> Option<PathBuf> {
        let envs = self.ctx.get_at(self.environments.as_ref()?)?.get();
        if !envs.snapshot().is_local_only() {
            return None;
        }
        Some(PathBuf::from(&envs.envs.get(LOCAL_TARGET)?.cwd))
    }

    async fn policy(&self) -> Option<(SensitiveDenylist, Arc<FileStorage>)> {
        let platform = self.platform.as_ref()?;
        Some((protected_workspace_paths(platform).await, self.ctx.get()?))
    }

    async fn resolve(
        path: &Path,
        protected: &SensitiveDenylist,
        files: &Arc<FileStorage>,
    ) -> Result<PathBuf, RpcError> {
        let invalid =
            || RpcError::invalid("Expected an accessible, unprotected absolute directory");
        if !path.is_absolute() || protected.overlaps(path) {
            return Err(invalid());
        }
        let root = tokio::fs::canonicalize(path).await.map_err(|_| invalid())?;
        if root.to_str().is_none()
            || protected.overlaps(&root)
            || !tokio::fs::metadata(&root).await.is_ok_and(|m| m.is_dir())
        {
            return Err(invalid());
        }
        let files = files.clone();
        let root = tokio::task::spawn_blocking(move || {
            dim_agent_capabilities::file_storage::check_workspace_boundary(&files, &root)
                .map(|()| root)
        })
        .await
        .map_err(directory_check_failed)?
        .map_err(|error| RpcError::invalid(error.to_string()))?;
        #[cfg(windows)]
        let root = PathBuf::from(host_platform::strip_windows_verbatim(
            root.to_str().unwrap(),
        ));
        Ok(root)
    }

    async fn set(&self, request: ReplaceDirectories) -> Result<serde_json::Value, RpcError> {
        #[cfg(feature = "testing")]
        let gate = testing::arrive(&self.session_id);
        let _replacement = self.additional.replacements.lock().await;
        #[cfg(feature = "testing")]
        if let Some(gate) = gate {
            gate.pause().await;
        }
        let mut next = Vec::new();
        if !request.directories.is_empty() {
            let nonlocal =
                || RpcError::invalid("Additional directories require a local-only Session");
            let cwd = self.local_cwd().ok_or_else(nonlocal)?;
            next = validate_directories(&self.ctx, self.external, cwd.clone(), request.directories)
                .await?;
            if self.local_cwd().as_ref() != Some(&cwd) {
                return Err(nonlocal());
            }
        }
        if !self.replace(next).await {
            return reply(crate::protocol::Empty {});
        }
        if let Some(tree) = self.tree.as_ref().and_then(|key| self.ctx.get_at(key)) {
            let mut update = environments_update();
            update.reload.retain(|target| target.source == ENVIRONMENT);
            let params = serde_json::to_value(update).expect("prompt update serializes");
            for line in tree.directory().lines {
                let call = LineCall::new(line.info.id, "prompt", "configure", vec![params.clone()]);
                if let Err(error) = self.scope.line_call(call).await {
                    tracing::warn!(%error, "additional directories prompt refresh failed");
                }
            }
        }
        reply(crate::protocol::Empty {})
    }

    async fn replace(&self, next: Vec<Directory>) -> bool {
        let removed = {
            let mut current = self.additional.roots.lock().unwrap();
            if current
                .iter()
                .map(|(_, root)| root)
                .eq(next.iter().map(|(_, root)| root))
            {
                *current = next;
                return false;
            }
            current.retain(|(_, root)| !next.iter().any(|(_, keep)| root == keep));
            std::mem::replace(&mut *current, next)
        };
        if let Some(platform) = &self.platform {
            let directory = self.directory.upgrade();
            for (_, path) in removed {
                cleanup_revoked_write_grant(&self.store, platform, directory.as_deref(), path)
                    .await;
            }
        }
        true
    }
}

impl ReadSessionGrants for StoreGrants {
    fn additional_directories(&self) -> BoxFuture<'_, Vec<PathBuf>> {
        Box::pin(async move {
            let mut entries = self.additional.roots.lock().unwrap().clone();
            if entries.is_empty() || self.local_cwd().is_none() {
                return Vec::new();
            }
            let deadline = Instant::now() + READ_LIMIT;
            let Ok(Some((protected, files))) = timeout_at(deadline, self.policy()).await else {
                return Vec::new();
            };
            let protected = Arc::new(protected);
            loop {
                let checked = futures_util::future::join_all(
                    entries
                        .iter()
                        .map(|entry| self.additional.check(entry, &protected, &files, deadline)),
                )
                .await;
                let current = self.additional.roots.lock().unwrap();
                let unchanged = *current == entries;
                if !unchanged && !current.is_empty() && Instant::now() < deadline {
                    entries.clone_from(&current);
                    continue;
                }
                return entries
                    .into_iter()
                    .zip(checked)
                    .filter(|(entry, valid)| *valid && (unchanged || current.contains(entry)))
                    .map(|((_, root), _)| root)
                    .collect();
            }
        })
    }

    fn grants(
        &self,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<SessionGrant>, dim_agent_capabilities::host::HostError>> {
        Box::pin(async move {
            let raw_cwd = self
                .environments
                .as_ref()
                .and_then(|key| self.ctx.get_at(key))
                .and_then(|envs| {
                    envs.get()
                        .envs
                        .get(LOCAL_TARGET)
                        .map(|entry| PathBuf::from(&entry.cwd))
                })
                .unwrap_or_else(|| self.fallback_workspace.clone());
            let workspace_root = canonical_workspace_root(raw_cwd).await;
            self.store
                .effective_grants(&self.session_id, workspace_root)
                .await
                .map_err(|error| dim_agent_capabilities::host::HostError::failed(error.to_string()))
        })
    }

    fn revision(&self) -> u64 {
        self.store.grants_revision()
    }
}

struct StoreGrantWriter {
    store: Arc<SessionStore>,
    session_id: String,
}

impl PersistSessionGrant for StoreGrantWriter {
    fn persist_grant(
        &self,
        scope: GrantScope,
        target: BoundGrantTarget,
    ) -> BoxFuture<'_, Result<(), dim_agent_capabilities::host::HostError>> {
        Box::pin(async move {
            let result = match scope {
                GrantScope::Session => {
                    self.store
                        .add_grant(&self.session_id, target.path, target.kind, target.mode)
                        .await
                }
                GrantScope::Workspace => {
                    self.store
                        .add_workspace_grant(
                            target.workspace_root,
                            target.path,
                            target.kind,
                            target.mode,
                        )
                        .await
                }
            };
            result
                .map_err(|error| dim_agent_capabilities::host::HostError::failed(error.to_string()))
        })
    }
}

struct SessionGrantsPlugin {
    driver: Key<ExternalDriverBinding>,
    tree: Option<Key<TimelineTree>>,
    host: Key<SessionGrants>,
    writer: Key<SessionGrantStore>,
    store: Key<SessionStore>,
    identity: Key<SessionScope>,
    config: Key<SessionScope>,
    methods: Key<SessionMethods>,
    environments: Option<Key<SessionEnvironments>>,
}
impl SessionGrantsPlugin {
    fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            driver: Key::named(EXTERNAL_DRIVER_BINDING_KEY)
                .instance(names.instance(dim_agent_runtime::SESSION_GROUP)?),
            tree: names
                .registered::<TimelineTree>()
                .then(|| names.key())
                .transpose()?,
            host: names.key()?,
            writer: names.key()?,
            store: names.key()?,
            identity: names.key()?,
            config: names.key()?,
            methods: names.key()?,
            environments: names
                .registered::<SessionEnvironments>()
                .then(|| names.key::<SessionEnvironments>())
                .transpose()?,
        })
    }
}
impl DynPlugin for SessionGrantsPlugin {
    fn name(&self) -> &str {
        "SessionGrants"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.store.erase(),
            self.identity.erase(),
            self.config.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let store = ctx.require_at(&self.store)?;
            let identity = ctx.require_at(&self.identity)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let methods = ctx.require_at(&self.methods)?;
            let platform = ctx.get::<HostPlatform>();
            let files = ctx.get::<FileStorage>();
            let session_id = identity.session_id().clone();
            let cwd = PathBuf::from(&config.cwd);
            let directory = ctx.root_ctx().get::<crate::agents::AgentDirectory>();
            let reader = Arc::new(StoreGrants {
                external: ctx.get_at(&self.driver).is_some(),
                platform: platform.clone(),
                directory: directory.as_ref().map(Arc::downgrade).unwrap_or_default(),
                additional: directory
                    .map(|directory| directory.additional_directories(&session_id))
                    .unwrap_or_default(),
                scope: identity,
                tree: self.tree.clone(),
                ctx: ctx.clone(),
                environments: self.environments.clone(),
                store: store.clone(),
                session_id: session_id.clone(),
                fallback_workspace: cwd.clone(),
            });
            ctx.provide_at(
                self.host.clone(),
                Arc::new(SessionGrants::new(reader.clone())),
            )?;
            let cleanup = reader.clone();
            ctx.effect(move || async move {
                if cleanup.scope.phase() >= dim_agent_runtime::SessionPhase::Closing {
                    cleanup.replace(Vec::new()).await;
                }
                Ok(())
            })?;
            SessionMethods::register_handler(
                &methods,
                ctx,
                "session.additional_directories",
                vec![MethodDecl::new(
                    "session.additional_directories.set",
                    true,
                    Interruption::Drain,
                )],
                Arc::new(move |call, _, _| {
                    let reader = reader.clone();
                    Box::pin(async move { reader.set(params(call.params)?).await })
                }),
            )?;
            ctx.provide_at(
                self.writer.clone(),
                Arc::new(SessionGrantStore::new(Arc::new(StoreGrantWriter {
                    store: store.clone(),
                    session_id: session_id.clone(),
                }))),
            )?;
            let owner = store.clone();
            let root_ctx = ctx.root_ctx().clone();
            SessionMethods::register_handler(
                &methods,
                ctx,
                "session.grants",
                ["session.grants.add", "session.grants.remove"]
                    .into_iter()
                    .map(|name| MethodDecl::new(name, true, Interruption::Report))
                    .collect(),
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let store = owner.clone();
                    let platform = platform.clone();
                    let files = files.clone();
                    let root_ctx = root_ctx.clone();
                    let session_id = session_id.clone();
                    let cwd = cwd.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "session.grants.add" => {
                                let p: AddGrant = params(value)?;
                                let path = resolve(&cwd, files.as_deref(), p.path).await?;
                                if p.mode == GrantMode::Write
                                    && let Some(platform) = &platform
                                {
                                    let info = platform.info().await.map_err(|error| {
                                        RpcError::app(
                                            -32000,
                                            "session_grants_failed",
                                            error.to_string(),
                                        )
                                    })?;
                                    let homes = &info.protected_product_homes;
                                    let blocked =
                                        is_protected_product_home_grant_write(homes, &path)
                                            && !(p.kind == GrantKind::Dir
                                                && is_modality_task_dir(homes, &path));
                                    if blocked {
                                        return Err(RpcError::invalid(
                                            "Write grants cannot target Dim's product home directory",
                                        ));
                                    }
                                }
                                store
                                    .add_grant(&session_id, path, p.kind, p.mode)
                                    .await
                                    .map_err(failed)?;
                                reply(crate::protocol::Empty {})
                            }
                            "session.grants.remove" => {
                                let p: RemoveGrant = params(value)?;
                                let targets =
                                    resolve_removal_targets(&cwd, files.as_deref(), p.path).await?;
                                let existing = store.grants(&session_id).await.map_err(failed)?;
                                let target = match targets {
                                    GrantRemovalTargets::Direct(path) => Some(path),
                                    targets @ GrantRemovalTargets::Tilde { .. } => {
                                        select_grant_removal_target(
                                            targets,
                                            existing.iter().map(|grant| grant.path.as_path()),
                                        )
                                        .map_err(RpcError::invalid)?
                                    }
                                };
                                if let Some(path) = target {
                                    let removed_write = existing.iter().any(|grant| {
                                        grant.path == path && grant.mode == GrantMode::Write
                                    });
                                    store
                                        .remove_grant(&session_id, path.clone())
                                        .await
                                        .map_err(failed)?;
                                    if removed_write && let Some(platform) = &platform {
                                        let directory =
                                            root_ctx.get::<crate::agents::AgentDirectory>();
                                        cleanup_revoked_write_grant(
                                            &store,
                                            platform,
                                            directory.as_deref(),
                                            path,
                                        )
                                        .await;
                                    }
                                }
                                reply(crate::protocol::Empty {})
                            }
                            _ => unreachable!("registered session grants method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

pub(crate) async fn cleanup_revoked_write_grant(
    store: &SessionStore,
    platform: &HostPlatform,
    directory: Option<&crate::agents::AgentDirectory>,
    removed_path: PathBuf,
) {
    let remaining_write_grants = match crate::storage::all_write_grant_paths(store).await {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(
                path = %removed_path.display(),
                %error,
                "failed to query remaining write grants before sandbox ACE cleanup"
            );
            return;
        }
    };
    let active_workspace_roots = directory
        .map(crate::agents::AgentDirectory::active_session_workspace_roots)
        .unwrap_or_default();
    let platform = platform.clone();
    let cleanup = tokio::task::spawn_blocking(move || {
        let target_key = canonical_write_root_key(removed_path.clone());
        let retained = remaining_write_grants
            .into_iter()
            .chain(active_workspace_roots)
            .any(|path| canonical_write_root_key(path) == target_key);
        if retained {
            return;
        }
        match host_platform::revoke_sandbox_write_root(&platform, &removed_path) {
            Ok(true) => {
                tracing::debug!(
                    path = %removed_path.display(),
                    "revoked sandbox write root ACE after grant removal"
                );
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    path = %removed_path.display(),
                    %error,
                    "failed to revoke sandbox write root ACE after grant removal"
                );
            }
        }
    })
    .await;
    if let Err(error) = cleanup {
        tracing::warn!(%error, "sandbox write root ACE cleanup task failed");
    }
}

fn canonical_write_root_key(path: PathBuf) -> String {
    let resolved =
        dim_agent_capabilities::host_platform::canonical_prefix(path.clone()).unwrap_or(path);
    normalize_write_root_key(&resolved)
}

fn normalize_write_root_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\")
            && rest.as_bytes().len() >= 2
            && rest.as_bytes()[0].is_ascii_alphabetic()
            && rest.as_bytes()[1] == b':'
        {
            rest.to_owned()
        } else {
            raw.into_owned()
        };
        let mut normalized = stripped.replace('/', "\\");
        while normalized.len() > 3 && normalized.ends_with('\\') {
            normalized.pop();
        }
        normalized.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        let mut normalized = path.to_string_lossy().into_owned();
        while normalized.len() > 1 && normalized.ends_with('/') {
            normalized.pop();
        }
        normalized
    }
}

async fn canonical_workspace_root(path: PathBuf) -> PathBuf {
    tokio::task::spawn_blocking(move || {
        dim_agent_capabilities::host_platform::canonical_prefix(path.clone()).unwrap_or(path)
    })
    .await
    .unwrap_or_default()
}

fn failed(error: dim_agent_runtime::AgentError) -> RpcError {
    RpcError::app(-32000, "session_grants_failed", error.to_string())
}

fn is_modality_task_dir(protected_homes: &[String], path: &std::path::Path) -> bool {
    let Ok(canonical) = dim_agent_capabilities::host_platform::canonical_prefix(path.to_path_buf())
    else {
        return false;
    };
    protected_homes
        .iter()
        .map(std::path::Path::new)
        .any(|home| {
            let tasks_root = home.join("modality").join("tasks");
            canonical.strip_prefix(&tasks_root).ok().is_some_and(|rel| {
                let mut components = rel.components();
                matches!(components.next(), Some(std::path::Component::Normal(_)))
                    && components.next().is_none()
            })
        })
}

async fn resolve(
    cwd: &std::path::Path,
    files: Option<&FileStorage>,
    path: String,
) -> Result<PathBuf, RpcError> {
    let cwd = cwd.to_path_buf();
    let effective_home = match files {
        Some(storage) => {
            Some(dim_agent_capabilities::file_storage::effective_resolution_home(storage).await)
        }
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        resolve_grant_path_with_home(&cwd, effective_home.as_deref(), &path)
    })
    .await
    .map_err(|error| {
        RpcError::app(
            -32000,
            "session_grants_failed",
            format!("grant path task failed: {error}"),
        )
    })?
    .map_err(RpcError::invalid)
}

async fn resolve_removal_targets(
    cwd: &std::path::Path,
    files: Option<&FileStorage>,
    path: String,
) -> Result<GrantRemovalTargets, RpcError> {
    let cwd = cwd.to_path_buf();
    let effective_home = match files {
        Some(storage) => {
            Some(dim_agent_capabilities::file_storage::effective_resolution_home(storage).await)
        }
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        resolve_grant_removal_targets(&cwd, effective_home.as_deref(), &path)
    })
    .await
    .map_err(|error| {
        RpcError::app(
            -32000,
            "session_grants_failed",
            format!("grant path task failed: {error}"),
        )
    })?
    .map_err(RpcError::invalid)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddGrant {
    path: String,
    kind: GrantKind,
    mode: GrantMode,
}
#[derive(Deserialize)]
struct RemoveGrant {
    path: String,
}
