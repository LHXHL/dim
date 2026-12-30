use super::{
    McpConnection, McpSession,
    config::{self, McpServerSettings, McpStdioTarget},
    daemon_environment,
    server::{
        McpServer, McpServerError, McpServerPlugin, McpStdioPolicy, ResolvedStdioTarget,
        SessionEnvLookup, resolve_stdio_target,
    },
    session::{self, contribution},
};
use crate::environment::EnvironmentAvailabilityChanged;
use dim_agent_capabilities::{
    environment::{SessionEnvironments, wait_for_version_change},
    methods::{self, Interruption, MethodCall, MethodDecl, RpcError, SessionMethods},
    tool_registry::{
        McpBindingOwner, McpToolProvenance, ToolProvider, ToolProviderChanged, ToolRegistry,
        ToolSourceSet, tool_provider_changes,
    },
};
use dim_agent_runtime::{Names, SESSION_GROUP, SessionLifecycle, SessionScope};
use dim_agent_types::{McpToolOrigin, McpToolSource};
use futures_util::future::{select_all, try_join_all};
use rutis::Ctx;
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberView, InstanceId, Key, TypeKey,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, watch},
    time::Instant,
};
use tokio_util::task::TaskTracker;

pub(super) const LEASE: Duration = Duration::from_secs(30);
const NAMESPACE: &str = "session.mcp_temporary";

fn temporary_expansion(configuration: &McpServerSettings) -> McpServerSettings {
    config::expand(
        configuration,
        config::Origin::User,
        &daemon_environment,
        &BTreeSet::new(),
    )
    .configuration
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attach {
    #[serde(rename = "sessionId")]
    _session_id: String,
    binding_id: uuid::Uuid,
    servers: BTreeMap<String, McpServerSettings>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Address {
    #[serde(rename = "sessionId")]
    _session_id: String,
    binding_id: uuid::Uuid,
}
#[derive(Clone)]
struct BindingState {
    generation: u64,
    ready: watch::Sender<Option<Result<(), RpcError>>>,
    changed: Arc<Notify>,
    owner: McpBindingOwner,
}

#[derive(Default)]
struct BindingStates {
    entries: Mutex<BTreeMap<uuid::Uuid, BindingState>>,
    next_generation: std::sync::atomic::AtomicU64,
}

impl BindingStates {
    fn insert(
        &self,
        id: uuid::Uuid,
        ready: watch::Sender<Option<Result<(), RpcError>>>,
        changed: Arc<Notify>,
        owner: McpBindingOwner,
    ) -> u64 {
        let generation = self
            .next_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.entries.lock().unwrap().insert(
            id,
            BindingState {
                generation,
                ready,
                changed,
                owner,
            },
        );
        generation
    }

    fn get(&self, id: uuid::Uuid, generation: u64) -> Option<BindingState> {
        self.entries
            .lock()
            .unwrap()
            .get(&id)
            .filter(|state| state.generation == generation)
            .cloned()
    }

    fn remove_if_generation(&self, id: uuid::Uuid, generation: u64) {
        let mut entries = self.entries.lock().unwrap();
        if entries
            .get(&id)
            .is_some_and(|state| state.generation == generation)
        {
            entries.remove(&id);
        }
    }
}

struct Binding {
    generation: u64,
    servers: BTreeMap<String, McpServerSettings>,
    view: FiberView,
    deadline: Mutex<Instant>,
    ready: watch::Receiver<Option<Result<(), RpcError>>>,
    owner: McpBindingOwner,
}
type Bindings = Arc<Mutex<BTreeMap<uuid::Uuid, Arc<Binding>>>>;
fn failed() -> RpcError {
    RpcError::service(
        "mcp_binding_failed",
        "Temporary MCP server initialization or connection failed",
    )
}
fn failed_because(error: &McpServerError) -> RpcError {
    match error {
        McpServerError::LocalStdioDisabled => {
            RpcError::service("mcp_local_stdio_disabled", error.to_string())
        }
        McpServerError::TargetNotAllowed { .. } => {
            RpcError::service("mcp_target_not_allowed", error.to_string())
        }
        McpServerError::TargetOffline { .. } => {
            RpcError::service("mcp_target_offline", error.to_string())
        }
        other => RpcError::service(
            "mcp_binding_failed",
            format!("Temporary MCP server initialization or connection failed: {other}"),
        ),
    }
}
fn attach_error(error: &McpServerError) -> RpcError {
    match error {
        McpServerError::LocalStdioDisabled
        | McpServerError::TargetNotAllowed { .. }
        | McpServerError::TargetOffline { .. } => failed_because(error),
        McpServerError::Configuration(_) => {
            RpcError::invalid("Invalid temporary MCP configuration")
        }
        other => failed_because(other),
    }
}
fn missing() -> RpcError {
    RpcError::service(
        "mcp_binding_missing",
        "Temporary MCP binding is absent; attach it again",
    )
}

pub(super) struct TemporaryMcp {
    identity: Key<dim_agent_runtime::SessionScope>,
    files: Key<dim_agent_capabilities::host::SessionFiles>,
    session: InstanceId,
    methods: Key<SessionMethods>,
    config: Key<SessionScope>,
    environments: Option<Key<SessionEnvironments>>,
    tools: Key<ToolRegistry>,
    lifecycle: Key<SessionLifecycle>,
    mcp: Key<McpSession>,
    policy: McpStdioPolicy,
    max_inline_text_bytes: usize,
}
impl TemporaryMcp {
    pub(super) fn new(
        names: &Names<'_>,
        policy: McpStdioPolicy,
        max_inline_text_bytes: usize,
    ) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            files: names.key()?,
            session: names.instance(SESSION_GROUP)?,
            methods: names.key()?,
            config: names.key()?,
            environments: names
                .registered::<SessionEnvironments>()
                .then(|| names.key::<SessionEnvironments>())
                .transpose()?,
            tools: names.key()?,
            lifecycle: names.key()?,
            mcp: names.key()?,
            policy,
            max_inline_text_bytes,
        })
    }
}
impl DynPlugin for TemporaryMcp {
    fn name(&self) -> &str {
        "TemporaryMcp"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.methods.erase(),
            self.lifecycle.erase(),
            self.config.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let bindings: Bindings = Arc::default();
            let states = Arc::new(BindingStates::default());
            let changed = Arc::new(Notify::new());
            let mutation = Arc::new(tokio::sync::Mutex::new(()));
            let tasks = TaskTracker::new();
            let stop = ctx.cancellation_token();
            let (cleanup, cleanup_states, draining) =
                (bindings.clone(), states.clone(), tasks.clone());
            ctx.effect(move || async move {
                draining.close();
                draining.wait().await;
                let pending = std::mem::take(&mut *cleanup.lock().unwrap());
                let mut failed = false;
                for (id, binding) in pending {
                    cleanup_states.remove_if_generation(id, binding.generation);
                    failed |= binding.view.shutdown().await.is_err();
                }
                if failed {
                    Err(ErrorKind::PluginFailed("Temporary MCP cleanup failed".into()).into())
                } else {
                    Ok(())
                }
            })?;
            let (expires, expiry_states, wake, expiry_mutation) = (
                bindings.clone(),
                states.clone(),
                changed.clone(),
                mutation.clone(),
            );
            tasks.spawn(async move {
                if !lifecycle.activated().await {
                    return;
                }
                loop {
                    let notified = wake.notified();
                    let deadline = expires
                        .lock()
                        .unwrap()
                        .values()
                        .map(|b| *b.deadline.lock().unwrap())
                        .min();
                    tokio::select! {
                        () = stop.cancelled()=>break,
                        () = lifecycle.closing()=>break,
                        () = notified=>{},
                        () = async {
                            match deadline {
                                Some(at) => tokio::time::sleep_until(at).await,
                                None => std::future::pending().await,
                            }
                        } => {},
                    }
                    let _mutation = expiry_mutation.lock().await;
                    let retired = {
                        let mut bindings = expires.lock().unwrap();
                        let ids: Vec<_> = bindings
                            .iter()
                            .filter(|(_, b)| {
                                *b.deadline.lock().unwrap() <= Instant::now()
                                    || b.ready.borrow().as_ref().is_some_and(Result::is_err)
                            })
                            .map(|(id, _)| *id)
                            .collect();
                        let mut retired = Vec::new();
                        for id in ids {
                            if let Some(binding) = bindings.remove(&id) {
                                expiry_states.remove_if_generation(id, binding.generation);
                                retired.push(binding);
                            }
                        }
                        retired
                    };
                    for binding in retired {
                        if let Err(error) = binding.view.shutdown().await {
                            tracing::warn!(%error, "temporary MCP cleanup failed");
                        }
                    }
                }
            });
            let identity = ctx
                .require_at(&self.identity)?
                .describe()
                .map_err(|error| {
                    rutis::Error::msg(format!("Session description unavailable: {error}"))
                })?;
            let states_key =
                Key::<BindingStates>::dynamic("temporary-mcp-states").instance(self.session);
            ctx.provide_at(states_key.clone(), states.clone())?;
            let environments =
                SessionEnvLookup::new(ctx.clone(), self.environments.clone(), &config);
            let policy = self.policy;
            let max_inline_text_bytes = self.max_inline_text_bytes;
            let context = ctx.clone();
            let (session, tools, lifecycle, mcp, config_key, environments_key, files_key) = (
                self.session,
                self.tools.clone(),
                self.lifecycle.clone(),
                self.mcp.clone(),
                self.config.clone(),
                self.environments.clone(),
                self.files.clone(),
            );
            SessionMethods::register_handler(
                &methods,
                ctx,
                NAMESPACE,
                ["attach", "renew", "detach"]
                    .into_iter()
                    .map(|name| {
                        MethodDecl::new(&format!("{NAMESPACE}.{name}"), true, Interruption::Drain)
                    })
                    .collect(),
                Arc::new(move |call, cancelled, _| {
                    let session_id = identity.session_id.clone();
                    let environments = environments.clone();
                    let MethodCall {
                        method,
                        params,
                        origin,
                    } = call;
                    let caller = origin.caller;
                    let (
                        bindings,
                        states,
                        states_key,
                        changed,
                        mutation,
                        ctx,
                        cwd,
                        tools,
                        lifecycle,
                        mcp,
                        config_key,
                        environments_key,
                        files_key,
                    ) = (
                        bindings.clone(),
                        states.clone(),
                        states_key.clone(),
                        changed.clone(),
                        mutation.clone(),
                        context.clone(),
                        config.cwd.clone(),
                        tools.clone(),
                        lifecycle.clone(),
                        mcp.clone(),
                        config_key.clone(),
                        environments_key.clone(),
                        files_key.clone(),
                    );
                    Box::pin(async move {
                        if method.ends_with(".attach") {
                            let mut input: Attach = methods::params(params)?;
                            if input.servers.is_empty() {
                                return Ok(json!({}));
                            }
                            for (name, configuration) in &mut input.servers {
                                if name.trim().is_empty() {
                                    return Err(RpcError::invalid("Empty MCP server name"));
                                }
                                if let Some(target) = configuration.stdio_target() {
                                    let resolved = resolve_stdio_target(
                                        &ctx,
                                        policy,
                                        Some(&environments),
                                        target,
                                    )
                                    .map_err(|error| attach_error(&error))?;
                                    if let McpServerSettings::Stdio { cwd: directory, .. } =
                                        configuration
                                        && resolved.target.is_local()
                                    {
                                        *directory =
                                            Some(resolved.cwd.unwrap_or_else(|| cwd.clone()));
                                    }
                                }
                                let expanded = temporary_expansion(configuration);
                                McpServerPlugin::new(name, expanded, Key::of())
                                    .map_err(|error| attach_error(&error))?;
                            }
                            let guard = mutation.lock().await;
                            let stale = {
                                let mut entries = bindings.lock().unwrap();
                                let expired = entries.get(&input.binding_id).is_some_and(|b| {
                                    *b.deadline.lock().unwrap() <= Instant::now()
                                        || b.ready.borrow().as_ref().is_some_and(Result::is_err)
                                        || b.view.state().error.is_some()
                                });
                                if expired {
                                    let removed = entries.remove(&input.binding_id);
                                    if let Some(ref stale) = removed {
                                        states.remove_if_generation(
                                            input.binding_id,
                                            stale.generation,
                                        );
                                    }
                                    removed
                                } else {
                                    None
                                }
                            };
                            if let Some(stale) = stale {
                                stale.view.shutdown().await.map_err(|_| failed())?;
                            }
                            let binding = {
                                let mut bindings = bindings.lock().unwrap();
                                if let Some(binding) = bindings.get(&input.binding_id) {
                                    if binding.servers != input.servers {
                                        return Err(RpcError::service(
                                            "mcp_binding_conflict",
                                            "Binding id already has different MCP configuration",
                                        ));
                                    }
                                    *binding.deadline.lock().unwrap() = Instant::now() + LEASE;
                                    if let Some(caller) = &caller {
                                        binding.owner.adopt(caller);
                                    }
                                    binding.clone()
                                } else {
                                    let owner = McpBindingOwner::default();
                                    if let Some(caller) = &caller {
                                        owner.adopt(caller);
                                    }
                                    let (ready, received) = watch::channel(None);
                                    let generation = states.insert(
                                        input.binding_id,
                                        ready,
                                        changed.clone(),
                                        owner.clone(),
                                    );
                                    let plugin = BindingPlugin {
                                        files: files_key,
                                        states: states_key,
                                        session_id,
                                        id: input.binding_id,
                                        generation,
                                        session,
                                        servers: input.servers.clone(),
                                        policy,
                                        max_inline_text_bytes,
                                        config: config_key,
                                        environments: environments_key,
                                        tools,
                                        lifecycle,
                                        mcp,
                                    };
                                    let view = ctx.plugin(Box::new(plugin) as Box<dyn DynPlugin>);
                                    let binding = Arc::new(Binding {
                                        generation,
                                        servers: input.servers,
                                        view,
                                        ready: received,
                                        deadline: Mutex::new(Instant::now() + LEASE),
                                        owner,
                                    });
                                    bindings.insert(input.binding_id, binding.clone());
                                    binding
                                }
                            };
                            changed.notify_one();
                            let loaded = (&binding.view).await.map_err(|_| failed());
                            drop(guard);
                            let mut ready = binding.ready.clone();
                            let result = async {
                          loaded?;
                          loop {
                            if let Some(result) = ready.borrow().clone() { return result; }
                            tokio::select! {
                                () = cancelled.cancelled()=>return Err(RpcError::interrupted()),
                                result = ready.changed() => {
                                    if result.is_err() {
                                        return Err(failed());
                                    }
                                },
                            }
                          }
                        }.await;
                            if result.is_err() {
                                let _guard = mutation.lock().await;
                                {
                                    let mut entries = bindings.lock().unwrap();
                                    let current = entries.get(&input.binding_id);
                                    if current.is_some_and(|current| Arc::ptr_eq(current, &binding))
                                    {
                                        entries.remove(&input.binding_id);
                                        states.remove_if_generation(
                                            input.binding_id,
                                            binding.generation,
                                        );
                                    }
                                }
                                let _ = binding.view.shutdown().await;
                            }
                            return result.map(|()| json!({}));
                        }
                        let address: Address = methods::params(params)?;
                        if method.ends_with(".renew") {
                            let bindings = bindings.lock().unwrap();
                            let binding = bindings.get(&address.binding_id).ok_or_else(missing)?;
                            if *binding.deadline.lock().unwrap() <= Instant::now() {
                                return Err(missing());
                            }
                            *binding.deadline.lock().unwrap() = Instant::now() + LEASE;
                            changed.notify_one();
                            return Ok(json!({}));
                        }
                        let _guard = mutation.lock().await;
                        let binding = bindings.lock().unwrap().remove(&address.binding_id);
                        if let Some(ref binding) = binding {
                            states.remove_if_generation(address.binding_id, binding.generation);
                        }
                        changed.notify_one();
                        if let Some(binding) = binding {
                            binding.view.shutdown().await.map_err(|_| failed())?;
                        }
                        Ok(json!({}))
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct Tools(Arc<Mutex<Vec<Arc<ToolSourceSet>>>>);
impl ToolProvider for Tools {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        self.0.lock().unwrap().clone()
    }
}
struct BindingPlugin {
    files: Key<dim_agent_capabilities::host::SessionFiles>,
    states: Key<BindingStates>,
    session_id: String,
    id: uuid::Uuid,
    generation: u64,
    session: InstanceId,
    servers: BTreeMap<String, McpServerSettings>,
    policy: McpStdioPolicy,
    max_inline_text_bytes: usize,
    config: Key<SessionScope>,
    environments: Option<Key<SessionEnvironments>>,
    tools: Key<ToolRegistry>,
    lifecycle: Key<SessionLifecycle>,
    mcp: Key<McpSession>,
}
impl DynPlugin for BindingPlugin {
    fn name(&self) -> &str {
        "TemporaryMcpBinding"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.states.erase(),
            self.config.erase(),
            self.tools.erase(),
            self.lifecycle.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let state = ctx
                .require_at(&self.states)?
                .get(self.id, self.generation)
                .ok_or_else(|| {
                    ErrorKind::PluginFailed("Temporary MCP binding state missing".into())
                })?;
            let files = ctx.get_at(&self.files);
            let registry = ctx.require_at(&self.tools)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let config = ctx
                .require_at(&self.config)?
                .describe()
                .map_err(|error| {
                    rutis::Error::msg(format!("Session description unavailable: {error}"))
                })?
                .config;
            let environments =
                SessionEnvLookup::new(ctx.clone(), self.environments.clone(), &config);
            let stop = ctx.cancellation_token();
            let tasks = TaskTracker::new();
            let (closing, draining) = (stop.clone(), tasks.clone());
            ctx.effect(move || async move {
                closing.cancel();
                draining.close();
                draining.wait().await;
                Ok(())
            })?;
            let prefix = format!("temporary_mcp_{}", self.id.simple());
            let sets = Arc::new(Mutex::new(Vec::new()));
            ToolRegistry::register_source(&registry, ctx, &prefix, Arc::new(Tools(sets.clone())))?;
            let elicitation = ctx.get_at(&self.mcp).and_then(|mcp| {
                let elicitation = session::elicitation(&mcp);
                elicitation.is_enabled().then(|| elicitation.clone())
            });
            let mut connections = Vec::new();
            let mut bound_targets: Vec<(Option<McpStdioTarget>, Option<ResolvedStdioTarget>)> =
                Vec::new();
            for (name, configuration) in &self.servers {
                let id = format!("temporary:{}:{name}", self.id);
                let key = Key::<McpServer>::dynamic(id.clone()).instance(self.session);
                let expanded = temporary_expansion(configuration);
                let resolved = match expanded.stdio_target() {
                    Some(target) => Some((
                        target.cloned(),
                        resolve_stdio_target(ctx, self.policy, Some(&environments), target)
                            .map_err(|error| ErrorKind::PluginFailed(error.to_string().into()))?,
                    )),
                    None => None,
                };
                if let Some((configured, initial)) = resolved {
                    bound_targets.push((configured, Some(initial)));
                }
                let plugin = McpServerPlugin::new(&id, expanded, key.clone())
                    .map_err(|_| ErrorKind::PluginFailed("Invalid temporary MCP server".into()))?
                    .with_policy(self.policy)
                    .with_environments(Some(environments.clone()))
                    .with_elicitation(elicitation.clone());
                let view = ctx.plugin(plugin);
                (&view).await.map_err(|_| {
                    ErrorKind::PluginFailed("Temporary MCP server failed to load".into())
                })?;
                let service = ctx.get_at(&key).ok_or_else(|| {
                    ErrorKind::PluginFailed("Temporary MCP server did not publish".into())
                })?;
                connections.push((
                    id,
                    name.clone(),
                    Arc::new(McpConnection::temporary(service)),
                ));
            }
            let (ready, changed, ctx, session, snapshotter, policy, max_inline_text_bytes) = (
                state.ready,
                state.changed,
                ctx.clone(),
                self.session,
                registry.clone(),
                self.policy,
                self.max_inline_text_bytes,
            );
            let owner = state.owner;
            let image_decode_budget = ctx
                .get::<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>()
                .unwrap_or_default();
            let session_id = self.session_id.clone();
            tasks.spawn(async move {
                let (avail_tx, mut avail_rx) = watch::channel(0u64);
                let avail_sub = ctx
                    .root_ctx()
                    .on::<EnvironmentAvailabilityChanged>(move |_, _| {
                        avail_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
                        async { Ok(None) }
                    })
                    .ok();
                let operation = async {
                    if !lifecycle.activated().await {
                        return Err(failed());
                    }
                    let session_envs = environments.get();
                    let mut watches: Vec<_> = connections
                        .iter()
                        .map(|(_, _, connection)| {
                            (connection.subscribe(), connection.tool_changes())
                        })
                        .collect();
                    let mut previous = None;
                    loop {
                        let env_version = session_envs.get().version;
                        let _ = avail_rx.borrow_and_update();
                        for (configured, expected) in &bound_targets {
                            let current = resolve_stdio_target(
                                &ctx,
                                policy,
                                Some(&environments),
                                configured.as_ref(),
                            )
                            .map_err(|error| failed_because(&error))?;
                            if expected.as_ref() != Some(&current) {
                                return Err(failed());
                            }
                        }
                        for (state, tools) in &mut watches {
                            state.borrow_and_update();
                            tools.borrow_and_update();
                        }
                        let lists = try_join_all(
                            connections
                                .iter()
                                .map(|(_, _, connection)| connection.tools(&stop)),
                        )
                        .await
                        .map_err(|error| failed_because(&error))?;
                        if previous.as_ref() != Some(&lists) {
                            let next = connections
                                .iter()
                                .zip(&lists)
                                .map(|((id, display_server, connection), tools)| {
                                    Arc::new(ToolSourceSet {
                                        key: format!("{prefix}:{id}"),
                                        version: uuid::Uuid::new_v4().to_string(),
                                        tools: tools
                                            .iter()
                                            .map(|tool| {
                                                contribution(
                                                    id,
                                                    tool,
                                                    connection.clone(),
                                                    stop.clone(),
                                                    super::session::McpToolStorage {
                                                        files: files.clone(),
                                                        image_decode_budget: image_decode_budget
                                                            .clone(),
                                                        max_inline_text_bytes,
                                                        session_id: session_id.clone(),
                                                    },
                                                    McpToolProvenance {
                                                        origin: McpToolOrigin {
                                                            source: McpToolSource::Temporary,
                                                            server: display_server.clone(),
                                                            tool: tool.name.clone(),
                                                            owner: None,
                                                        },
                                                        owner: Some(owner.clone()),
                                                    },
                                                )
                                            })
                                            .collect(),
                                    })
                                })
                                .collect();
                            *sets.lock().unwrap() = next;
                            let changed = ToolProviderChanged {
                                name: tool_provider_changes(session),
                            };
                            ctx.emit(changed).map_err(|_| failed())?;
                            previous = Some(lists);
                        }
                        let _ = snapshotter.declarations();
                        ready.send_replace(Some(Ok(())));
                        if session_envs.get().version != env_version {
                            continue;
                        }
                        tokio::select! {
                            () = stop.cancelled()=>return Ok(()),
                            () = lifecycle.closing()=>return Ok(()),
                            result = avail_rx.changed() => {
                                if result.is_err() {
                                    return Ok(());
                                }
                            },
                            _ = wait_for_version_change(&session_envs, env_version) => {},
                            _ = select_all(watches.iter_mut().map(|(state, tools)| {
                                Box::pin(async move {
                                    tokio::select! {
                                        r = state.changed() => r,
                                        r = tools.changed() => r,
                                    }
                                })
                            })) => {},
                        }
                    }
                };
                tokio::pin!(operation);
                let result = tokio::select! {
                    () = stop.cancelled() => Ok(()),
                    () = lifecycle.closing() => Ok(()),
                    result = &mut operation => result,
                };
                if let Some(sub) = avail_sub {
                    let _ = sub.dispose().await;
                }
                stop.cancel();
                if let Err(error) = result {
                    ready.send_replace(Some(Err(error)));
                    changed.notify_one();
                }
            });
            Ok(Effect::Done)
        })
    }
}
