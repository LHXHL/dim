use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvironmentManifest, MountTarget, SessionEnvError, SessionEnvState, SessionEnvironments,
    SessionEnvironmentsState, wait_for_version_change,
};
use dim_agent_capabilities::host::session_broadcast::{SessionNotice, notify};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params,
};
use dim_agent_capabilities::prompt::sources as prompt_sources;
use dim_agent_capabilities::prompt::{self, Prompt};
use dim_agent_capabilities::timeline_tree::TimelineTree;
use dim_agent_runtime::{
    BranchDirectoryState, ConfigureOutcome, LineCall, Names, RouteError, RoutedSession,
    SessionConfig, SessionEnvironmentsConfig, SessionLifecycle, SessionPhase, SessionScope,
};
use dim_agent_types::ROOT_BRANCH_ID;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::environment::{
    EnvironmentAvailabilityChanged, ExecutionEnvironments, ProvisionedTargetGuard,
    map_provider_rpc_error,
};
use crate::protocol::EnvProvisionProvider;
use crate::storage::SessionStore;

pub(crate) const NAMESPACE: &str = "session.env";
const UNAVAILABLE: &str = "environments_unavailable";
const FAILED: &str = "environments_failed";
const REFRESH_UNHEALTHY_TIMEOUT: Duration = Duration::from_secs(5);
const MEMBER_ADOPT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ADOPT_ATTEMPTS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnvView {
    pub target: MountTarget,
    pub cwd: String,
    pub online: bool,
    pub on_demand: bool,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<EnvironmentManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnvironmentsReply {
    pub envs: Vec<SessionEnvView>,
    pub default_env: MountTarget,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct AvailabilityHold {
    pub after_read: Option<(MountTarget, Duration)>,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

pub(crate) struct SessionEnvironmentsPlugin {
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    lifecycle: Key<SessionLifecycle>,
    environments: Key<SessionEnvironments>,
    methods: Key<SessionMethods>,
    store: Option<Key<SessionStore>>,
}

impl SessionEnvironmentsPlugin {
    pub(crate) fn new(names: &Names<'_>, stored: bool) -> Result<Self, Error> {
        Ok(Self {
            tree: names.key()?,
            scope: names.key()?,
            lifecycle: names.key()?,
            environments: names.key()?,
            methods: names.key()?,
            store: stored.then(|| names.key()).transpose()?,
        })
    }
}

struct EnvHandler {
    tree: Arc<TimelineTree>,
    scope: Arc<SessionScope>,
    ctx: Ctx,
    key: Key<SessionEnvironments>,
    gate: tokio::sync::Mutex<()>,
    notice_lock: Mutex<()>,
    store: Option<Arc<SessionStore>>,
}

impl EnvHandler {
    fn cell(&self) -> Result<Arc<SessionEnvironments>, RpcError> {
        if self.ctx.cancellation_token().is_cancelled() {
            return Err(RpcError::closed());
        }
        self.ctx.get_at(&self.key).ok_or_else(|| {
            RpcError::app(
                -32000,
                UNAVAILABLE,
                "This Session's execution environments are unavailable",
            )
        })
    }

    fn registry(&self) -> Option<Arc<ExecutionEnvironments>> {
        self.ctx.root_ctx().get::<ExecutionEnvironments>()
    }

    fn render_snapshot(
        &self,
        snapshot: SessionEnvironmentsState,
        outcome: Option<&'static str>,
        event_override: Option<(&MountTarget, bool, &[String], Option<EnvironmentManifest>)>,
    ) -> SessionEnvironmentsReply {
        let registry = self.registry();
        let mut envs = Vec::with_capacity(snapshot.envs.len());
        for (raw_target, entry) in snapshot.envs {
            let Ok(target) = MountTarget::parse(&raw_target) else {
                continue;
            };
            let (online, services, manifest) = match event_override {
                Some((event_target, online, services, ref manifest)) if event_target == &target => {
                    (online, services.to_vec(), manifest.clone())
                }
                _ => match registry.as_deref() {
                    Some(registry) => {
                        let services = registry.available_services(&target);
                        match registry.readiness(&target) {
                            Some(manifest) => (true, services, Some(manifest)),
                            None if target.is_local() => (true, services, None),
                            None => (false, services, None),
                        }
                    }
                    None => (target.is_local(), Vec::new(), None),
                },
            };
            let on_demand = snapshot.on_demand_envs.contains(target.as_str());
            envs.push(SessionEnvView {
                target,
                cwd: entry.cwd,
                online,
                on_demand,
                services,
                manifest,
            });
        }
        let default_env = MountTarget::parse(&snapshot.default_env).unwrap_or(MountTarget::Local);
        SessionEnvironmentsReply {
            envs,
            default_env,
            version: snapshot.version,
            outcome,
        }
    }

    fn managed_by_parent(&self) -> bool {
        if let Some(cell) = self.ctx.get_at(&self.key) {
            return dim_agent_capabilities::environment::managed_parent(cell.as_ref()).is_some();
        }
        self.ctx
            .root_ctx()
            .get::<dim_agent_capabilities::environment::SessionEnvironmentResolver>()
            .is_some_and(|resolver| resolver.leader_of(&self.scope.session_id()).is_some())
    }

    fn writable(&self) -> Result<(), RpcError> {
        if self.managed_by_parent() {
            return Err(RpcError::app(
                -32000,
                "env_managed_by_parent",
                "A member session follows its parent session's environments",
            ));
        }
        Ok(())
    }

    async fn get(&self) -> Result<Value, RpcError> {
        let cell = self.cell()?;
        if dim_agent_capabilities::environment::managed_parent(cell.as_ref()).is_some() {
            let snapshot = cell.get();
            if let Some(message) = &snapshot.invalid {
                return Err(RpcError::app(
                    -32000,
                    UNAVAILABLE,
                    format!("the parent session's execution environments are invalid: {message}"),
                ));
            }
        }
        if let Some(registry) = self.registry() {
            let snapshot = cell.get();
            let unhealthy: Vec<MountTarget> = snapshot
                .envs
                .keys()
                .filter_map(|raw| MountTarget::parse(raw).ok())
                .filter(|target| registry.is_unhealthy(target))
                .collect();
            if !unhealthy.is_empty() {
                let refreshes = unhealthy
                    .iter()
                    .map(|target| registry.refresh_unhealthy(target, REFRESH_UNHEALTHY_TIMEOUT));
                futures_util::future::join_all(refreshes).await;
            }
        }
        let reply = self.render_snapshot(cell.get(), None, None);
        serialize_reply(&reply)
    }

    fn branch_prompt(&self, branch: &str) -> Option<Arc<Prompt>> {
        let index = self.ctx.root_ctx().get::<crate::agents::AgentIndex>()?;
        let (_, session) = index.session(&self.scope.session_id())?;
        session.line(branch).ok()?.service::<Prompt>().ok()
    }

    async fn adopt_parent_branch(
        &self,
        branch: &str,
        cell: &SessionEnvironments,
        version: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<&'static str>, RpcError> {
        for attempt in 0..MAX_ADOPT_ATTEMPTS {
            if cancel.is_cancelled() {
                return Err(RpcError::interrupted());
            }
            if cell.get().version != version {
                return Ok(None);
            }
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(RpcError::interrupted()),
                result = adopt_environments(&self.scope, branch) => result,
            };
            match result {
                Ok(ConfigureOutcome::Adopted) => return Ok(Some("adopted")),
                Ok(ConfigureOutcome::Unchanged) => return Ok(Some("unchanged")),
                Ok(ConfigureOutcome::Superseded) => {
                    if cell.get().version != version {
                        return Ok(None);
                    }
                    if attempt + 1 < MAX_ADOPT_ATTEMPTS {
                        let prompt = self.branch_prompt(branch);
                        if !wait_for_superseding_prompt(prompt.as_deref(), cell, version, cancel)
                            .await?
                        {
                            return Ok(None);
                        }
                        continue;
                    }
                    tracing::debug!(
                        session = %self.scope.session_id(),
                        %branch,
                        version,
                        "parent environment adoption superseded"
                    );
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    async fn adopt_parent_branches(
        &self,
        version: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<&'static str>, RpcError> {
        let cell = self.cell()?;
        let root = self
            .adopt_parent_branch(ROOT_BRANCH_ID, &cell, version, cancel)
            .await?;
        if cell.get().version == version {
            let branches: Vec<String> = self
                .tree
                .directory()
                .lines
                .into_iter()
                .filter(|info| {
                    info.info.id != ROOT_BRANCH_ID && info.state == BranchDirectoryState::Open
                })
                .map(|info| info.info.id)
                .collect();
            if !branches.is_empty() {
                let tasks = branches.into_iter().map(|branch| {
                    let cell = &cell;
                    async move {
                        match self
                            .adopt_parent_branch(&branch, cell, version, cancel)
                            .await
                        {
                            Ok(_) => Ok(()),
                            Err(error) if cancel.is_cancelled() => Err(error),
                            Err(error) => {
                                tracing::warn!(
                                    error = ?error,
                                    %branch,
                                    "session environments were not adopted on a loaded branch"
                                );
                                Ok(())
                            }
                        }
                    }
                });
                for result in futures_util::future::join_all(tasks).await {
                    result?;
                }
            }
        }
        Ok(root)
    }

    async fn finish_mutation(
        &self,
        guard: tokio::sync::MutexGuard<'_, ()>,
        session_id: &str,
        updated: SessionEnvironmentsState,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let version = updated.version;
        drop(guard);
        let result = self.adopt_parent_branches(version, cancel).await;
        #[cfg(feature = "testing")]
        if let Some(hold) = self.ctx.root_ctx().get::<AvailabilityHold>()
            && hold.after_read.is_some()
            && self.notice_lock.try_lock().is_err()
        {
            hold.release.notify_one();
        }
        let notice_guard = self.notice_lock.lock().unwrap();
        if self
            .ctx
            .get_at(&self.key)
            .is_some_and(|cell| cell.get().version == version)
        {
            let notice_outcome = match &result {
                Ok(outcome) => Some(outcome.unwrap_or("adopted")),
                Err(_) => None,
            };
            let notice = self.render_snapshot(updated.clone(), notice_outcome, None);
            self.broadcast(session_id, &notice);
        }
        drop(notice_guard);
        self.adopt_members(version, cancel).await?;
        let outcome = result?;
        let reply = self
            .ctx
            .get_at(&self.key)
            .map(|cell| self.render_snapshot(cell.get(), outcome, None))
            .unwrap_or_else(|| self.render_snapshot(updated, outcome, None));
        serialize_reply(&reply)
    }

    async fn adopt_members(
        &self,
        version: u64,
        cancel: &CancellationToken,
    ) -> Result<(), RpcError> {
        if cancel.is_cancelled() {
            return Err(RpcError::interrupted());
        }
        let (Some(directory), Ok(cell)) = (
            self.ctx.root_ctx().get::<crate::agents::AgentDirectory>(),
            self.cell(),
        ) else {
            return Ok(());
        };
        let mut tasks = Vec::new();
        for member in directory.loaded_members_of(&self.scope.session_id()) {
            let Ok(tree) = member.session().session_service::<TimelineTree>() else {
                continue;
            };
            for info in tree.directory().lines {
                if info.state == BranchDirectoryState::Open {
                    tasks.push(adopt_member_branch(
                        member.clone(),
                        info.info.id,
                        &cell,
                        version,
                        cancel,
                    ));
                }
            }
        }
        if tasks.is_empty() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(RpcError::interrupted()),
            result = tokio::time::timeout(
                MEMBER_ADOPT_TIMEOUT,
                futures_util::future::join_all(tasks),
            ) => {
                if result.is_err() {
                    tracing::warn!(
                        session = %self.scope.session_id(),
                        version,
                        timeout_secs = MEMBER_ADOPT_TIMEOUT.as_secs(),
                        "timed out waiting for loaded member sessions to refresh environments"
                    );
                }
                Ok(())
            }
        }
    }

    fn broadcast(&self, session_id: &str, reply: &SessionEnvironmentsReply) {
        notify(
            &self.ctx,
            session_id,
            SessionNotice {
                source: "SessionEnvironments".into(),
                kind: "environments".into(),
                data: serde_json::to_value(reply).expect("session environments reply is JSON"),
            },
        );
    }

    async fn attach(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        self.writable()?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            #[serde(default)]
            target: Option<String>,
            #[serde(default)]
            cwd: Option<String>,
            #[serde(default)]
            make_default: bool,
            #[serde(default)]
            owner: bool,
            #[serde(default)]
            on_demand: bool,
            #[serde(default)]
            provision: Option<EnvProvisionProvider>,
        }
        let Params {
            session_id,
            target,
            cwd,
            make_default,
            owner,
            on_demand,
            provision,
        } = params(value)?;
        if on_demand && provision.is_some() {
            return Err(RpcError::invalid(
                "provisioned environments cannot be marked as on-demand",
            ));
        }
        let explicit_cwd = cwd
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        let (target, resolved_cwd, mut provision_guard) = match provision {
            Some(provider) => {
                let registry = self.registry().ok_or_else(|| {
                    RpcError::app(-32000, UNAVAILABLE, "Execution environments unavailable")
                })?;
                if !registry.has_provider(provider.as_str()) {
                    return Err(RpcError::app(
                        -32000,
                        UNAVAILABLE,
                        format!(
                            "Execution environment provider `{}` is unavailable",
                            provider.as_str()
                        ),
                    ));
                }
                let target = match target
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    Some(raw) => {
                        let parsed = MountTarget::parse(raw)
                            .map_err(|error| RpcError::invalid(error.to_string()))?;
                        if parsed.is_local() {
                            return Err(RpcError::invalid(
                                "local environment cannot be provisioned",
                            ));
                        }
                        parsed
                    }
                    None => {
                        let generated = registry
                            .generate_target_name(provider.as_str())
                            .ok_or_else(|| {
                                RpcError::app(
                                    -32000,
                                    UNAVAILABLE,
                                    format!(
                                        "Execution environment provider `{}` is unavailable",
                                        provider.as_str()
                                    ),
                                )
                            })?;
                        MountTarget::remote(generated)
                            .map_err(|error| RpcError::invalid(error.to_string()))?
                    }
                };
                let cell = self.cell()?;
                if cell.get().on_demand_envs.contains(target.as_str()) {
                    return Err(RpcError::invalid(
                        "a provisioned environment cannot take over an on-demand target",
                    ));
                }
                let mut guard = ProvisionedTargetGuard::new(registry);
                let reply = guard
                    .provision(
                        provider.as_str(),
                        Some(target),
                        explicit_cwd.clone(),
                        Some(session_id.clone()),
                        &cancel,
                    )
                    .await
                    .map_err(map_provider_rpc_error)?;
                let actual_target = reply.target;
                let resolved_cwd = explicit_cwd.unwrap_or(reply.remote_root);
                (actual_target, resolved_cwd, Some(guard))
            }
            None => {
                let raw_target = target.ok_or_else(|| {
                    RpcError::invalid("target is required unless provision is specified")
                })?;
                let target = MountTarget::parse(&raw_target)
                    .map_err(|error| RpcError::invalid(error.to_string()))?;
                if on_demand && target.is_local() {
                    return Err(RpcError::invalid(
                        "the local environment cannot be marked as on-demand",
                    ));
                }
                let resolved_cwd = match explicit_cwd {
                    Some(path) if target.is_local() => crate::protocol::session_cwd(&path).await?,
                    Some(path) => path,
                    None if target.is_local() => {
                        let config = self
                            .scope
                            .describe()
                            .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?
                            .config;
                        crate::protocol::session_cwd(&config.cwd)
                            .await
                            .map_err(|_| {
                                RpcError::invalid(
                                    "cwd must be provided when attaching the local environment",
                                )
                            })?
                    }
                    None => {
                        let registry = self.registry().ok_or_else(|| {
                            RpcError::app(-32000, UNAVAILABLE, "Execution environments unavailable")
                        })?;
                        let manifest = match registry.readiness(&target) {
                            Some(manifest) => manifest,
                            None => registry.describe(&target).await.map_err(|_| {
                                RpcError::app(
                                    -32000,
                                    "env_offline",
                                    format!(
                                        "Environment `{target}` is offline; provide cwd or connect it first"
                                    ),
                                )
                            })?,
                        };
                        if let Some(first) = manifest
                            .roots
                            .first()
                            .map(|value| value.trim())
                            .filter(|value| !value.is_empty())
                        {
                            first.to_owned()
                        } else if !manifest.home.trim().is_empty() {
                            manifest.home
                        } else {
                            "/".to_owned()
                        }
                    }
                };
                if target.is_local()
                    && let Some(storage) = self
                        .ctx
                        .get::<dim_agent_capabilities::file_storage::FileStorage>()
                {
                    dim_agent_capabilities::file_storage::check_workspace_boundary(
                        &storage,
                        std::path::Path::new(&resolved_cwd),
                    )
                    .map_err(|error| RpcError::invalid(error.to_string()))?;
                }
                (target, resolved_cwd, None)
            }
        };

        let guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => {
                if let Some(guard) = provision_guard.take() {
                    guard.rollback().await;
                }
                return Err(RpcError::interrupted());
            }
        };
        let cell = match self.cell() {
            Ok(cell) => cell,
            Err(error) => {
                if let Some(guard) = provision_guard.take() {
                    guard.rollback().await;
                }
                return Err(error);
            }
        };
        if let Some(guard) = provision_guard.as_ref()
            && !guard.claims_intact()
        {
            if let Some(guard) = provision_guard.take() {
                guard.rollback().await;
            }
            return Err(RpcError::closed());
        }

        let current = cell.get();
        if provision_guard.is_some() && current.on_demand_envs.contains(target.as_str()) {
            if let Some(guard) = provision_guard.take() {
                guard.rollback().await;
            }
            return Err(RpcError::invalid(
                "a provisioned environment cannot take over an on-demand target",
            ));
        }
        if on_demand
            && let Some(provider) = self
                .registry()
                .and_then(|registry| registry.forbids_on_demand(&target))
        {
            return Err(RpcError::invalid(format!(
                "environments managed by provider `{provider}` cannot be marked as on-demand"
            )));
        }
        let mut envs = current.envs;
        envs.insert(
            target.as_str().to_owned(),
            dim_agent_runtime::SessionEnvEntry {
                cwd: resolved_cwd.clone(),
            },
        );
        let mut on_demand_envs = current.on_demand_envs;
        if on_demand {
            on_demand_envs.insert(target.as_str().to_owned());
        }
        let default_env = if make_default {
            target.as_str().to_owned()
        } else {
            current.default_env
        };
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig { envs, default_env };
        if let Some(store) = self.store.as_deref() {
            let written = if on_demand {
                store
                    .mark_session_environment_on_demand(&session_id, &persisted, target.as_str())
                    .await
            } else {
                store
                    .set_session_environments(&session_id, Some(persisted.clone()), None)
                    .await
            };
            if let Err(error) = written {
                if let Some(guard) = provision_guard.take() {
                    guard.rollback().await;
                }
                return Err(RpcError::app(-32000, FAILED, error.to_string()));
            }
        }
        let updated = match dim_agent_capabilities::environment::replace_session_environments(
            &cell,
            persisted,
            on_demand_envs,
        ) {
            Ok(updated) => updated,
            Err(error) => {
                if let Some(guard) = provision_guard.take() {
                    guard.rollback().await;
                }
                return Err(map_env_error(error));
            }
        };
        if let Some(guard) = provision_guard.take() {
            if !guard.commit_owner(&session_id) {
                return Err(RpcError::closed());
            }
        } else if owner && let Some(registry) = self.registry() {
            registry.bind_owner_session(&target, session_id.clone());
        }
        self.finish_mutation(guard, &session_id, updated, &cancel)
            .await
    }

    async fn set_default(
        &self,
        value: Value,
        cancel: CancellationToken,
    ) -> Result<Value, RpcError> {
        self.writable()?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            target: String,
        }
        let Params { session_id, target } = params(value)?;
        let target =
            MountTarget::parse(&target).map_err(|error| RpcError::invalid(error.to_string()))?;

        let cell = self.cell()?;
        let guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };

        let current = cell.get();
        if !current.envs.contains_key(target.as_str()) {
            return Err(map_env_error(SessionEnvError::NotAllowed {
                target: target.as_str().to_owned(),
            }));
        }
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig {
            envs: current.envs,
            default_env: target.as_str().to_owned(),
        };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_environments(&session_id, Some(persisted.clone()), None)
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let updated = dim_agent_capabilities::environment::replace_session_environments(
            &cell,
            persisted,
            current.on_demand_envs,
        )
        .map_err(map_env_error)?;
        self.finish_mutation(guard, &session_id, updated, &cancel)
            .await
    }

    async fn detach(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        self.writable()?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            target: String,
        }
        let Params { session_id, target } = params(value)?;
        let target =
            MountTarget::parse(&target).map_err(|error| RpcError::invalid(error.to_string()))?;

        let cell = self.cell()?;
        let guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };

        let current = cell.get();
        if !current.envs.contains_key(target.as_str()) {
            return Err(map_env_error(SessionEnvError::NotAllowed {
                target: target.as_str().to_owned(),
            }));
        }
        if current.envs.len() <= 1 {
            return Err(map_env_error(SessionEnvError::LastEnvironment));
        }
        let mut envs = current.envs;
        envs.remove(target.as_str());
        let mut on_demand_envs = current.on_demand_envs;
        on_demand_envs.remove(target.as_str());
        let default_env = if current.default_env == target.as_str() {
            envs.keys()
                .next()
                .cloned()
                .expect("remaining environment exists")
        } else {
            current.default_env
        };
        let persisted = dim_agent_runtime::SessionEnvironmentsConfig { envs, default_env };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_environments(&session_id, Some(persisted.clone()), None)
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let updated = dim_agent_capabilities::environment::replace_session_environments(
            &cell,
            persisted,
            on_demand_envs,
        )
        .map_err(map_env_error)?;
        if let Some(registry) = self.registry() {
            let _ = registry.teardown_if_owned_by(&target, &session_id).await;
        }
        self.finish_mutation(guard, &session_id, updated, &cancel)
            .await
    }
}

impl DynPlugin for SessionEnvironmentsPlugin {
    fn name(&self) -> &str {
        "SessionEnvironments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        let mut injects = vec![
            self.tree.erase(),
            self.scope.erase(),
            self.lifecycle.erase(),
            self.methods.erase(),
        ];
        if let Some(store) = &self.store {
            injects.push(store.erase());
        }
        injects
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let scope = ctx.require_at(&self.scope)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let methods = ctx.require_at(&self.methods)?;
            let store = match &self.store {
                Some(key) => Some(ctx.require_at(key)?),
                None => None,
            };

            let session_id = scope.session_id().clone();
            let cleanup_root = ctx.root_ctx();
            let tasks = TaskTracker::new();
            let handler = Arc::new(EnvHandler {
                tree,
                scope,
                ctx: ctx.clone(),
                key: self.environments.clone(),
                gate: tokio::sync::Mutex::new(()),
                notice_lock: Mutex::new(()),
                store,
            });
            let availability_handler = handler.clone();
            let availability_session_id = session_id.clone();
            let availability_cancel = ctx.cancellation_token();
            let availability_lifecycle = lifecycle.clone();
            let (availability_tx, mut availability_rx) = tokio::sync::mpsc::unbounded_channel();
            let subscription = ctx.on::<EnvironmentAvailabilityChanged>(
                move |event: Arc<EnvironmentAvailabilityChanged>, _| {
                    let _ = availability_tx.send((*event).clone());
                    async { Ok(None) }
                },
            )?;
            #[cfg(feature = "testing")]
            let hold = cleanup_root.get::<AvailabilityHold>();
            tasks.spawn(async move {
                #[cfg(feature = "testing")]
                if let Some(hold) = hold.as_ref().filter(|hold| hold.after_read.is_none()) {
                    hold.entered.notify_one();
                    tokio::select! {
                        _ = availability_cancel.cancelled() => {}
                        _ = availability_lifecycle.closing() => {}
                        _ = hold.release.notified() => {}
                    }
                }
                let activated = tokio::select! {
                    _ = availability_cancel.cancelled() => false,
                    active = availability_lifecycle.activated() => active,
                };
                if !activated {
                    let _ = subscription.dispose().await;
                    return;
                }
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = availability_cancel.cancelled() => break,
                        _ = availability_lifecycle.closing() => break,
                        received = availability_rx.recv() => match received {
                            Some(event) => event,
                            None => break,
                        },
                    };
                    if availability_handler.scope.phase() != SessionPhase::Active {
                        continue;
                    }
                    let Ok(cell) = availability_handler.cell() else {
                        continue;
                    };
                    let _notice = availability_handler.notice_lock.lock().unwrap();
                    let current = cell.get();
                    if !current.envs.contains_key(event.target.as_str()) {
                        continue;
                    }
                    #[cfg(feature = "testing")]
                    if let Some(hold) = &hold
                        && let Some((target, timeout)) = &hold.after_read
                        && target == &event.target
                        && event.online
                    {
                        hold.entered.notify_one();
                        tokio::task::block_in_place(|| {
                            tokio::runtime::Handle::current()
                                .block_on(tokio::time::timeout(*timeout, hold.release.notified()))
                                .expect("availability snapshot was not released");
                        });
                    }
                    let reply = availability_handler.render_snapshot(
                        current,
                        None,
                        Some((
                            &event.target,
                            event.online,
                            event.services.as_slice(),
                            event.manifest,
                        )),
                    );
                    availability_handler.broadcast(&availability_session_id, &reply);
                }
                let _ = subscription.dispose().await;
            });
            ctx.effect(move || async move {
                tasks.close();
                tasks.wait().await;
                if !lifecycle.unloading()
                    && let Some(registry) = cleanup_root.get::<ExecutionEnvironments>()
                {
                    registry.teardown_owned_by(&session_id).await;
                }
                Ok(())
            })?;
            SessionMethods::register_handler(
                &methods,
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.env.get", false, Interruption::Report),
                    MethodDecl::new("session.env.attach", true, Interruption::Report),
                    MethodDecl::new("session.env.set_default", true, Interruption::Report),
                    MethodDecl::new("session.env.detach", true, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let handler = handler.clone();
                    let MethodCall { method, params, .. } = call;
                    Box::pin(async move {
                        match method.as_str() {
                            "session.env.get" => handler.get().await,
                            "session.env.attach" => handler.attach(params, cancel).await,
                            "session.env.set_default" => handler.set_default(params, cancel).await,
                            "session.env.detach" => handler.detach(params, cancel).await,
                            other => Err(RpcError::invalid(format!(
                                "unknown session.env method: {other}"
                            ))),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

pub(crate) struct MemberEnvironments {
    pub state: Arc<Mutex<SessionEnvState>>,
    pub inherited: InheritedEnvironments,
}

pub(crate) enum InheritedEnvironments {
    Implicit { cwd: String },
    Explicit(SessionEnvironmentsConfig, BTreeSet<String>),
}

impl InheritedEnvironments {
    pub(crate) fn stored(&self) -> Option<SessionEnvironmentsConfig> {
        match self {
            Self::Implicit { .. } => None,
            Self::Explicit(config, _) => Some(config.clone()),
        }
    }

    pub(crate) fn on_demand_envs(&self) -> BTreeSet<String> {
        match self {
            Self::Implicit { .. } => BTreeSet::new(),
            Self::Explicit(_, marks) => marks.clone(),
        }
    }

    pub(crate) fn cwd(&self) -> &str {
        match self {
            Self::Implicit { cwd } => cwd,
            Self::Explicit(config, _) => config
                .envs
                .get(&config.default_env)
                .map(|entry| entry.cwd.as_str())
                .expect("the default environment is in the set"),
        }
    }

    pub(crate) fn local_cwd(&self) -> Option<&str> {
        match self {
            Self::Implicit { cwd } => Some(cwd),
            Self::Explicit(config, _) => config.envs.get("local").map(|entry| entry.cwd.as_str()),
        }
    }
}

pub(crate) fn inherited_from_state(
    config: &SessionConfig,
    state: &Arc<Mutex<SessionEnvState>>,
) -> Result<InheritedEnvironments, String> {
    let rendered = SessionEnvironments::from_shared(state.clone(), None).get();
    if let Some(message) = &rendered.invalid {
        return Err(format!(
            "the parent session's execution environments are invalid: {message}"
        ));
    }
    let mut envs = BTreeMap::new();
    for (raw, entry) in &rendered.envs {
        let target = MountTarget::parse(raw).map_err(|error| {
            format!("the parent environment `{raw}` is not a valid target: {error}")
        })?;
        envs.insert(target.as_str().to_owned(), entry.clone());
    }
    let default_env = MountTarget::parse(&rendered.default_env).map_err(|error| {
        format!(
            "the parent default environment `{}` is not a valid target: {error}",
            rendered.default_env
        )
    })?;
    if !envs.contains_key(default_env.as_str()) {
        return Err(format!(
            "the parent default environment `{default_env}` is not in its environment set"
        ));
    }
    if config.environments.is_none()
        && envs.len() == 1
        && envs
            .get("local")
            .is_some_and(|entry| entry.cwd == config.cwd)
    {
        return Ok(InheritedEnvironments::Implicit {
            cwd: config.cwd.clone(),
        });
    }
    Ok(InheritedEnvironments::Explicit(
        SessionEnvironmentsConfig {
            envs,
            default_env: default_env.as_str().to_owned(),
        },
        rendered.on_demand_envs,
    ))
}

pub(crate) async fn resolve_member_environments(
    index: &crate::agents::AgentIndex,
    leader: &str,
) -> Result<MemberEnvironments, String> {
    let state = index
        .family_state(leader)
        .await
        .map_err(|error| error.to_string())?;
    let config = match index.session(leader) {
        Some((_, session)) => session.config().clone(),
        None => stored_config(index, leader).await?,
    };
    let inherited = inherited_from_state(&config, &state)?;
    Ok(MemberEnvironments { state, inherited })
}

async fn stored_config(
    index: &crate::agents::AgentIndex,
    leader: &str,
) -> Result<SessionConfig, String> {
    let store = index
        .session_store()
        .ok_or_else(|| format!("the parent session {leader} is not readable"))?;
    store
        .session_config(leader)
        .await
        .map_err(|error| format!("the parent session's configuration is unavailable: {error}"))?
        .ok_or_else(|| format!("the parent session {leader} is not readable"))
}

#[derive(Debug)]
enum AdoptError {
    Route(RouteError),
    Decode(serde_json::Error),
}

impl From<AdoptError> for RpcError {
    fn from(error: AdoptError) -> Self {
        match error {
            AdoptError::Route(error) => error.into(),
            AdoptError::Decode(error) => RpcError::app(-32603, "configure", error.to_string()),
        }
    }
}

async fn adopt_member_branch(
    member: RoutedSession,
    branch: String,
    cell: &SessionEnvironments,
    version: u64,
    cancel: &CancellationToken,
) {
    let id = member.session().id();
    for attempt in 0..MAX_ADOPT_ATTEMPTS {
        if cancel.is_cancelled()
            || member.session().is_closing()
            || member.session().is_unloading()
            || cell.get().version != version
        {
            return;
        }
        match adopt_environments(member.scope(), &branch).await {
            Ok(ConfigureOutcome::Superseded) if attempt + 1 < MAX_ADOPT_ATTEMPTS => {
                let prompt = member
                    .session()
                    .line(&branch)
                    .ok()
                    .and_then(|line| line.service::<Prompt>().ok());
                if !matches!(
                    wait_for_superseding_prompt(prompt.as_deref(), cell, version, cancel).await,
                    Ok(true)
                ) {
                    return;
                }
            }
            Ok(ConfigureOutcome::Superseded) => {
                tracing::debug!(session = %id, %branch, "member environment adoption superseded");
                return;
            }
            Ok(_)
            | Err(AdoptError::Route(
                RouteError::NoService { .. }
                | RouteError::NotDataFace { .. }
                | RouteError::WrongScope { .. },
            )) => return,
            Err(error) => {
                tracing::warn!(?error, session = %id, %branch, "member environments not adopted");
                return;
            }
        }
    }
}

async fn wait_for_superseding_prompt(
    prompt: Option<&Prompt>,
    cell: &SessionEnvironments,
    version: u64,
    cancel: &CancellationToken,
) -> Result<bool, RpcError> {
    let Some(prompt) = prompt else {
        return Ok(cell.get().version == version);
    };
    let targets = prompt_sources::environments_update().reload;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(RpcError::interrupted()),
        _ = wait_for_version_change(cell, version) => Ok(false),
        _ = prompt::wait_pending(prompt, &targets) => Ok(cell.get().version == version),
    }
}

async fn adopt_environments(
    scope: &SessionScope,
    line: &str,
) -> Result<ConfigureOutcome, AdoptError> {
    let request = prompt_sources::environments_update();
    let reply = scope
        .line_call(LineCall::new(
            line,
            "prompt",
            "configure",
            vec![serde_json::to_value(&request).expect("a configure request is data")],
        ))
        .await
        .map_err(AdoptError::Route)?;
    serde_json::from_value(reply.unwrap_or_default()).map_err(AdoptError::Decode)
}

fn map_env_error(error: SessionEnvError) -> RpcError {
    match error {
        SessionEnvError::NotAllowed { .. } => {
            RpcError::app(-32000, "env_not_allowed", error.to_string())
        }
        SessionEnvError::Offline { .. } => RpcError::app(-32000, "env_offline", error.to_string()),
        SessionEnvError::LastEnvironment => {
            RpcError::app(-32000, "env_last_remaining", error.to_string())
        }
        SessionEnvError::Invalid { .. } => RpcError::invalid(error.to_string()),
    }
}

fn serialize_reply(reply: &impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(reply).map_err(|error| RpcError::app(-32603, FAILED, error.to_string()))
}
