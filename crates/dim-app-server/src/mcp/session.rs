use super::{
    ConnectionRetirement, McpConnection, McpError, McpServerEntry, McpSource,
    config::McpServerSettings,
    server::{
        APP_MEDIA_TYPE, McpServerError, McpServerState, McpStdioPolicy, McpTool,
        ResolvedStdioTarget, SessionEnvLookup, ToolScope, ViewFailure, resolve_stdio_target,
    },
};
use crate::environment::EnvironmentAvailabilityChanged;
use dim_agent_capabilities::{
    environment::{
        LOCAL_TARGET, SERVICE_HOST_PLATFORM, SessionEnvironments, parse_env_service_name,
        wait_for_version_change,
    },
    host::{HostError, HostFuture, ToolConcurrency, ToolExecutionContext},
    methods::SessionMethods,
    tool_registry::{
        McpBindingOwner, McpToolProvenance, ToolContribution, ToolHandler, ToolProvider,
        ToolProviderChanged, ToolRegistry, ToolSourceSet, tool_provider_changes,
    },
};
use dim_agent_runtime::{
    AgentBuilder, CollaborationRole, Names, PublicService, SESSION_GROUP, SessionLifecycle,
    SessionLoader, SessionScope, StateCell,
};
use dim_agent_types::{
    McpToolOrigin, McpToolSource, ToolCall, ToolContent, ToolContentBlock, ToolDefinition,
    ToolMetadata, ToolResult, ToolSource,
};
use rutis::host::diagnostics::ServiceChanged;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error, Event};
use rutis_bridge::session::host_key;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub fn install(builder: &mut AgentBuilder) {
    crate::register_names(builder.catalog_mut());
    builder
        .session_extension_part::<dim_agent_runtime::SessionInstanceDefinition>(
            super::publication::GROUP,
            "McpServer",
            |names, value| {
                Ok(Box::new(super::publication::ConnectionPlugin::new(
                    value,
                    names.instance(dim_agent_runtime::SESSION_GROUP)?,
                )))
            },
        )
        .require_part("McpSession")
        .require_part("TemporaryMcp");
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum McpSourceState {
    Disabled,
    Connecting,
    Ready { version: String },
    Failed { message: String },
    Disconnected { message: String },
    AuthRequired { expired: bool },
}
impl McpSourceState {
    pub fn into_wire(self) -> (&'static str, Option<String>, Option<String>) {
        match self {
            Self::Disabled => ("disabled", None, None),
            Self::Connecting => ("connecting", None, None),
            Self::Ready { version } => ("ready", Some(version), None),
            Self::Failed { message } => ("failed", None, Some(message)),
            Self::Disconnected { message } => ("disconnected", None, Some(message)),
            Self::AuthRequired { expired } => (
                "auth_required",
                None,
                Some(
                    if expired {
                        "authorization expired"
                    } else {
                        "authorization required"
                    }
                    .into(),
                ),
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSessionState {
    pub servers: BTreeMap<String, McpSourceState>,
    pub catalog_error: Option<String>,
    pub closed: bool,
}

pub fn state_changes(session_id: &str) -> String {
    format!("mcp/session/{session_id}")
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct McpStateChanged {
    channel: String,
}
impl Event for McpStateChanged {
    const NAME: &'static str = "mcp.state_changed";
    type Value = ();
    fn name(&self) -> &str {
        &self.channel
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpWidgetResult {
    pub server: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: dim_agent_types::JsonSchema,
    pub uri: String,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<dim_agent_types::JsonObject>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallResult {
    pub content: ToolContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<dim_agent_types::JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<dim_agent_types::JsonObject>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum McpAppError {
    #[error("the tool declares no widget document")]
    Absent,
    #[error("the widget document is not a text/html;profile=mcp-app resource")]
    Unsupported,
    #[error("the tool is not callable by an app")]
    NotCallable,
    #[error("the MCP server is not an entry of this Session")]
    UnknownServer,
    #[error("the MCP server has no usable connection")]
    Unavailable,
    #[error("the request did not reach the MCP connection")]
    Refused,
    #[error("the request reached the MCP connection and its outcome is unknown")]
    Unknown,
}
impl From<ViewFailure> for McpAppError {
    fn from(failure: ViewFailure) -> Self {
        match failure {
            ViewFailure::Refused(McpServerError::AuthRequired { .. })
            | ViewFailure::Refused(McpServerError::InsufficientScope(_))
            | ViewFailure::Unanswered(McpServerError::AuthRequired { .. })
            | ViewFailure::Unanswered(McpServerError::InsufficientScope(_)) => Self::Unavailable,
            ViewFailure::Refused(_) => Self::Refused,
            ViewFailure::Unanswered(_) => Self::Unknown,
        }
    }
}

const MAX_APP_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_INLINE_TEXT_BYTES: usize = 32 * 1024;
const OFFLOAD_PREVIEW_MAX_BYTES: usize = 2 * 1024;
const MAX_STORED_LINE_BYTES: usize = 8 * 1024;

fn usable(state: McpServerState) -> bool {
    matches!(
        state,
        McpServerState::Disconnected | McpServerState::Connected
    )
}

pub struct McpSession {
    files: Option<Arc<dim_agent_capabilities::host::SessionFiles>>,
    image_decode_budget: Arc<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>,
    max_inline_text_bytes: usize,
    session_id: String,
    connections: super::McpOwner,
    elicitation: Arc<super::McpElicitation>,
    entries: Mutex<BTreeMap<String, Published>>,
    names: Mutex<BTreeMap<String, PublishedTool>>,
    state: StateCell<McpSessionState>,
    ctx: Ctx,
    session: InstanceId,
    refresh: watch::Sender<()>,
    stopped: CancellationToken,
}

pub(super) fn elicitation(session: &McpSession) -> &Arc<super::McpElicitation> {
    &session.elicitation
}

struct Published {
    set: Arc<ToolSourceSet>,
    connection: Arc<McpConnection>,
}

#[derive(Clone)]
struct PublishedTool {
    server: String,
    name: String,
}
impl PublicService for McpSession {}
#[rutis::service]
impl McpSession {
    pub fn state(&self) -> McpSessionState {
        self.state.get()
    }
    pub fn refresh(&self) -> Result<(), McpError> {
        if self.stopped.is_cancelled() {
            return Err(McpError::Closed);
        }
        self.refresh.send_replace(());
        Ok(())
    }
    fn update_state(&self, update: impl FnOnce(&mut McpSessionState)) {
        self.state.update(update);
        self.state_changed();
    }
    fn set_state(&self, state: McpSessionState) {
        self.state.set(state);
        self.state_changed();
    }
    fn state_changed(&self) {
        if let Err(error) = self.ctx.emit(McpStateChanged {
            channel: state_changes(&self.session_id),
        }) {
            tracing::warn!(%error, "failed to publish mcp.state_changed");
        }
    }
    fn publish(
        &self,
        id: &str,
        published: Option<(Arc<ToolSourceSet>, Arc<McpConnection>)>,
        status: McpSourceState,
        cancel: &CancellationToken,
    ) {
        let mut entries = self.entries.lock().unwrap();
        let mut names = self.names.lock().unwrap();
        if cancel.is_cancelled() {
            return;
        }
        match published {
            Some((set, connection)) => {
                names.retain(|_, tool| tool.server != id);
                for tool in &set.tools {
                    if let Some(origin) = published_tool(&tool.definition) {
                        names.insert(tool.definition.name.clone(), origin.clone());
                        names.insert(
                            dim_agent_capabilities::tool_registry::mcp_names::legacy(
                                &origin.server,
                                &origin.name,
                            ),
                            origin,
                        );
                    }
                }
                entries.insert(id.to_owned(), Published { set, connection });
            }
            None => {
                entries.remove(id);
            }
        }
        self.update_state(|state| {
            state.servers.insert(id.to_owned(), status);
        });
        drop(names);
        drop(entries);
        self.tools_changed();
    }
    fn remove(&self, id: &str) {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(id);
        self.update_state(|state| {
            state.servers.remove(id);
        });
        drop(entries);
        self.tools_changed();
    }
    fn clear_published(&self, id: &str) {
        let removed = self.entries.lock().unwrap().remove(id).is_some();
        if removed {
            self.tools_changed();
        }
    }
    fn tools_changed(&self) {
        if let Err(error) = self.ctx.emit(ToolProviderChanged {
            name: tool_provider_changes(self.session),
        }) {
            tracing::warn!(%error, "failed to publish tools.provider_changed");
        }
    }

    pub async fn widget(
        &self,
        published: String,
    ) -> std::result::Result<McpWidgetResult, McpAppError> {
        if self.stopped.is_cancelled() {
            return Err(McpAppError::Unavailable);
        }
        let cancel = self.stopped.child_token();
        let _dropped = cancel.clone().drop_guard();
        let resolved = self
            .names
            .lock()
            .unwrap()
            .get(&published)
            .cloned()
            .ok_or(McpAppError::Absent)?;
        let server = resolved.server;
        let name = resolved.name;
        let connection = {
            let entries = self.entries.lock().unwrap();
            entries
                .get(&server)
                .map(|entry| entry.connection.clone())
                .ok_or(McpAppError::Unavailable)?
        };
        if !usable(connection.state()) {
            return Err(McpAppError::Unavailable);
        }
        let discovered = connection.discovered().ok_or(McpAppError::Absent)?;
        let tool = discovered
            .iter()
            .find(|tool| tool.name == name)
            .ok_or(McpAppError::Absent)?;
        let uri = tool
            .ui
            .as_ref()
            .and_then(|ui| ui.resource_uri.clone())
            .ok_or(McpAppError::Absent)?;
        if !uri.starts_with("ui://") {
            return Err(McpAppError::Unsupported);
        }
        let document = connection
            .resource(uri.clone(), &cancel)
            .await
            .map_err(McpAppError::from)?;
        let mime_type = document.mime_type.ok_or(McpAppError::Unsupported)?;
        if mime_type != APP_MEDIA_TYPE {
            return Err(McpAppError::Unsupported);
        }
        let size = match (&document.text, &document.blob) {
            (Some(text), None) => text.len(),
            (None, Some(blob)) => base64::decoded_len_estimate(blob.len()),
            _ => return Err(McpAppError::Unsupported),
        };
        if size > MAX_APP_DOCUMENT_BYTES {
            return Err(McpAppError::Unsupported);
        }
        Ok(McpWidgetResult {
            server,
            name,
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
            uri,
            mime_type,
            text: document.text,
            blob: document.blob,
            app: document
                .meta
                .and_then(|meta| meta.get("ui").and_then(|ui| ui.as_object()).cloned()),
        })
    }

    pub async fn call(
        &self,
        server: String,
        tool: String,
        arguments: dim_agent_types::JsonObject,
    ) -> std::result::Result<McpAppCallResult, McpAppError> {
        if self.stopped.is_cancelled() {
            return Err(McpAppError::Unavailable);
        }
        let cancel = self.stopped.child_token();
        let _dropped = cancel.clone().drop_guard();
        if !self.state.get().servers.contains_key(&server) {
            return Err(McpAppError::UnknownServer);
        }
        let connection = {
            let entries = self.entries.lock().unwrap();
            entries
                .get(&server)
                .map(|entry| entry.connection.clone())
                .ok_or(McpAppError::Unavailable)?
        };
        if !usable(connection.state()) {
            return Err(McpAppError::Unavailable);
        }
        let discovered = connection.discovered().ok_or(McpAppError::Unavailable)?;
        let tool = discovered
            .iter()
            .find(|discovered| discovered.name == tool)
            .ok_or(McpAppError::Absent)?;
        if !tool.ui.as_ref().is_none_or(|ui| ui.allows(ToolScope::App)) {
            return Err(McpAppError::NotCallable);
        }
        let answer = connection
            .call_result(tool.name.clone(), arguments, &cancel)
            .await
            .map_err(McpAppError::from)?;
        Ok(McpAppCallResult {
            content: ToolContent::Blocks(answer.content),
            structured_content: answer.structured_content,
            is_error: answer.is_error,
            meta: answer.meta,
        })
    }
}
struct Sources(Arc<McpSession>);
impl ToolProvider for Sources {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        self.0
            .entries
            .lock()
            .unwrap()
            .values()
            .map(|entry| entry.set.clone())
            .collect()
    }
}

pub struct McpSessionPlugin {
    files: Key<dim_agent_capabilities::host::SessionFiles>,
    identity: Key<dim_agent_runtime::SessionScope>,
    session: InstanceId,
    mcp: Key<McpSession>,
    directory: Key<super::McpOperations>,
    config: Key<SessionScope>,
    environments: Option<Key<SessionEnvironments>>,
    loader: Key<SessionLoader>,
    lifecycle: Key<SessionLifecycle>,
    tools: Key<ToolRegistry>,
    methods: Key<SessionMethods>,
    responders: Key<super::ElicitationResponders>,
    max_inline_text_bytes: usize,
}
impl McpSessionPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            files: names.key()?,
            identity: names.key()?,
            session: names.instance(SESSION_GROUP)?,
            mcp: names.key()?,
            directory: super::management_key(),
            config: names.key()?,
            environments: names
                .registered::<SessionEnvironments>()
                .then(|| names.key::<SessionEnvironments>())
                .transpose()?,
            loader: names.key()?,
            lifecycle: names.key()?,
            tools: names.key()?,
            methods: names.key()?,
            responders: names.key()?,
            max_inline_text_bytes: DEFAULT_MAX_INLINE_TEXT_BYTES,
        })
    }

    pub fn with_max_inline_text_bytes(mut self, bytes: usize) -> Self {
        self.max_inline_text_bytes = bytes;
        self
    }
}
impl DynPlugin for McpSessionPlugin {
    fn name(&self) -> &str {
        "McpSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.directory.erase(),
            self.identity.erase(),
            self.config.erase(),
            self.loader.erase(),
            self.lifecycle.erase(),
            self.tools.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let directory = ctx.require_at(&self.directory)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let loader = ctx.require_at(&self.loader)?;
            let session = ctx.require_at(&self.lifecycle)?;
            let tools = ctx.require_at(&self.tools)?;
            let methods = ctx.require_at(&self.methods)?;
            let identity = ctx.require_at(&self.identity)?;
            let session_id = identity.session_id();
            let elicitation = super::McpElicitation::new(
                ctx,
                session_id.clone(),
                config.interactive && config.collaboration_role == CollaborationRole::Leader,
                ctx.get_at(&self.responders),
            );
            let environments =
                SessionEnvLookup::new(ctx.clone(), self.environments.clone(), &config);
            let settings = super::config::settings_changes(ctx)?;
            let applied = directory.applied();
            let stopped = ctx.cancellation_token();
            let owner = Arc::new(McpSession {
                files: ctx.get_at(&self.files),
                image_decode_budget: ctx
                    .get::<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>()
                    .unwrap_or_default(),
                max_inline_text_bytes: self.max_inline_text_bytes,
                session_id,
                connections: super::McpOwner::in_session(
                    ctx.clone(),
                    loader,
                    self.session,
                    identity,
                    environments.clone(),
                    elicitation.is_enabled().then(|| elicitation.clone()),
                ),
                elicitation: elicitation.clone(),
                entries: Mutex::default(),
                names: Mutex::default(),
                state: StateCell::new(McpSessionState::default()),
                ctx: ctx.clone(),
                session: self.session,
                refresh: watch::Sender::new(()),
                stopped: stopped.clone(),
            });
            let refresh = owner.refresh.subscribe();
            let tasks = TaskTracker::new();
            let cleanup = owner.clone();
            let drain = tasks.clone();
            let publication = directory.clone();
            ctx.effect(move || async move {
                cleanup.elicitation.close();
                drain.close();
                drain.wait().await;
                cleanup.entries.lock().unwrap().clear();
                cleanup.names.lock().unwrap().clear();
                cleanup.set_state(McpSessionState {
                    closed: true,
                    ..Default::default()
                });
                publication.refresh();
                Ok(())
            })?;
            ctx.provide_at(self.mcp.clone(), owner.clone())?;
            ToolRegistry::register_source(&tools, ctx, "mcp", Arc::new(Sources(owner.clone())))?;
            elicitation.register_methods(&methods, ctx)?;
            let watcher = elicitation.clone();
            let clients_disposer = ctx
                .listen::<dim_agent_capabilities::agent_loop::environment_clients::ClientsChanged>()
                .name(
                    dim_agent_capabilities::agent_loop::environment_clients::clients_changes(
                        &owner.session_id,
                    ),
                )
                .on(move |_, _| {
                    watcher.cancel_unanswered();
                    async { Ok(None) }
                })?;
            let close_elicitation = elicitation;
            ctx.effect(move || async move {
                let _ = clients_disposer.dispose().await;
                close_elicitation.close();
                Ok(())
            })?;
            let workers = tasks.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = owner.stopped.cancelled() => return,
                    published = session.activated() => if !published { return },
                }
                let (env_tx, env_rx) = watch::channel(0u64);
                let root = owner.ctx.root_ctx();
                let service_tx = env_tx.clone();
                let service_sub = root
                    .on::<ServiceChanged>(move |event: Arc<ServiceChanged>, _| {
                        if event.scope.is_none()
                            && let Some(name) = event.key.name()
                            && event.key.instance_id().is_none()
                            && host_key(name).erase() == event.key
                            && parse_env_service_name(name)
                                .is_some_and(|(service, _)| service == SERVICE_HOST_PLATFORM)
                        {
                            service_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
                        }
                        async { Ok(None) }
                    })
                    .ok();
                let availability_sub = root
                    .on::<EnvironmentAvailabilityChanged>(move |_, _| {
                        env_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
                        async { Ok(None) }
                    })
                    .ok();
                let changes = Changes {
                    settings,
                    applied,
                    refresh,
                    environments: env_rx,
                };
                reconcile(directory, owner, environments, &session, changes, workers).await;
                if let Some(sub) = service_sub {
                    let _ = sub.dispose().await;
                }
                if let Some(sub) = availability_sub {
                    let _ = sub.dispose().await;
                }
            });
            Ok(Effect::Done)
        })
    }
}

struct Changes {
    settings: watch::Receiver<()>,
    applied: watch::Receiver<BTreeMap<super::McpSource, super::McpApplication>>,
    refresh: watch::Receiver<()>,
    environments: watch::Receiver<u64>,
}

#[derive(PartialEq, Eq)]
enum StdioTargetState {
    Remote,
    Resolved(ResolvedStdioTarget),
    LocalStdioDisabled,
    TargetNotAllowed(String),
    TargetOffline(String),
    Configuration(&'static str),
    Other(String),
}

fn stdio_target_state(
    ctx: &Ctx,
    policy: McpStdioPolicy,
    environments: &SessionEnvLookup,
    configuration: &McpServerSettings,
) -> StdioTargetState {
    let Some(target) = configuration.stdio_target() else {
        return StdioTargetState::Remote;
    };
    match resolve_stdio_target(ctx, policy, Some(environments), target) {
        Ok(resolved) => StdioTargetState::Resolved(resolved),
        Err(McpServerError::LocalStdioDisabled) => StdioTargetState::LocalStdioDisabled,
        Err(McpServerError::TargetNotAllowed { target }) => {
            StdioTargetState::TargetNotAllowed(target)
        }
        Err(McpServerError::TargetOffline { target }) => StdioTargetState::TargetOffline(target),
        Err(McpServerError::Configuration(message)) => StdioTargetState::Configuration(message),
        Err(error) => StdioTargetState::Other(error.to_string()),
    }
}

struct Active {
    entry: McpServerEntry,
    target_state: StdioTargetState,
    cancel: CancellationToken,
    lease: Arc<Lease>,
}

#[derive(Default)]
struct Lease(Mutex<Option<Arc<McpConnection>>>);
impl Lease {
    fn hold(&self, connection: &Arc<McpConnection>) {
        *self.0.lock().unwrap() = Some(connection.clone());
    }
    fn release(&self) {
        *self.0.lock().unwrap() = None;
    }
}

fn start_discovery(
    directory: &Arc<super::McpOperations>,
    owner: &Arc<McpSession>,
    project: Option<usize>,
    id: &str,
    cancel: &CancellationToken,
    lease: &Arc<Lease>,
    tasks: &TaskTracker,
) {
    owner.update_state(|state| {
        state
            .servers
            .insert(id.to_owned(), McpSourceState::Connecting);
    });
    tasks.spawn(discover(
        directory.clone(),
        owner.clone(),
        project,
        id.to_owned(),
        cancel.clone(),
        lease.clone(),
    ));
}

async fn reconcile(
    directory: Arc<super::McpOperations>,
    owner: Arc<McpSession>,
    environments: SessionEnvLookup,
    session: &SessionLifecycle,
    mut changes: Changes,
    tasks: TaskTracker,
) {
    let mut active: BTreeMap<String, Active> = BTreeMap::new();
    let mut force = false;
    let policy = directory.policy();
    let session_envs = environments.get();
    let closing = session.closing();
    tokio::pin!(closing);
    loop {
        if owner.stopped.is_cancelled() {
            break;
        }
        let env_state = session_envs.get();
        let env_version = env_state.version;
        let project = env_state
            .envs
            .get(LOCAL_TARGET)
            .map(|entry| entry.cwd.trim())
            .filter(|cwd| !cwd.is_empty())
            .and_then(|cwd| directory.project_root(Path::new(cwd)));
        let _ = changes.environments.borrow_and_update();
        let catalog = tokio::select! {
            biased;
            _ = &mut closing => break,
            catalog = directory.catalog(project, &owner.stopped) => catalog,
        };
        match catalog {
            Ok(catalog) => {
                owner.update_state(|state| state.catalog_error = None);
                let entries = catalog.servers;
                let mut retired_any = false;
                active.retain(|id, active| {
                    let keep = !active.cancel.is_cancelled()
                        && entries.get(id).is_some_and(|next| {
                            next.source == active.entry.source
                                && next.configuration == active.entry.configuration
                                && stdio_target_state(
                                    &owner.ctx,
                                    policy,
                                    &environments,
                                    &next.configuration,
                                ) == active.target_state
                        });
                    if !keep {
                        retired_any = true;
                        active.cancel.cancel();
                        active.lease.release();
                        if !entries.get(id).is_some_and(McpServerEntry::enabled) {
                            owner.remove(id);
                        } else {
                            owner.clear_published(id);
                        }
                    }
                    keep
                });
                if retired_any {
                    directory.refresh();
                }
                if force {
                    for (id, active) in active.iter_mut() {
                        active.cancel.cancel();
                        active.cancel = owner.stopped.child_token();
                        if active.entry.enabled() {
                            start_discovery(
                                &directory,
                                &owner,
                                project,
                                id,
                                &active.cancel,
                                &active.lease,
                                &tasks,
                            );
                        }
                    }
                }
                for (id, entry) in entries {
                    if active.contains_key(&id) {
                        continue;
                    }
                    let target_state =
                        stdio_target_state(&owner.ctx, policy, &environments, &entry.configuration);
                    let cancel = owner.stopped.child_token();
                    let lease = Arc::new(Lease::default());
                    if entry.enabled() {
                        start_discovery(&directory, &owner, project, &id, &cancel, &lease, &tasks);
                    } else {
                        owner.publish(&id, None, McpSourceState::Disabled, &cancel);
                    }
                    active.insert(
                        id,
                        Active {
                            entry,
                            target_state,
                            cancel,
                            lease,
                        },
                    );
                }
            }
            Err(error) => {
                owner.update_state(|state| state.catalog_error = Some(error.to_string()));
            }
        }
        if session_envs.get().version != env_version {
            force = false;
            continue;
        }
        force = tokio::select! {
            biased;
            _ = &mut closing => break,
            _ = owner.stopped.cancelled() => break,
            result = changes.refresh.changed() => { if result.is_err() { break; } true },
            result = changes.settings.changed() => { if result.is_err() { break; } false },
            result = changes.applied.changed() => { if result.is_err() { break; } false },
            result = changes.environments.changed() => { if result.is_err() { break; } false },
            _ = wait_for_version_change(&session_envs, env_version) => false,
        };
    }
    for (_, active) in active {
        active.cancel.cancel();
        active.lease.release();
    }
}

async fn discover(
    directory: Arc<super::McpOperations>,
    owner: Arc<McpSession>,
    project: Option<usize>,
    id: String,
    cancel: CancellationToken,
    lease: Arc<Lease>,
) {
    let mut held = None;
    let result = async {
        let connection = directory
            .server(owner.connections.clone(), project, id.clone(), &cancel)
            .await?;
        let source = connection
            .source()
            .expect("a configured MCP connection names its source");
        lease.hold(&connection);
        held = Some(connection.clone());
        let mut changed = connection.tool_changes();
        let mut state = connection.subscribe();
        let mut credential = connection.credential_changes();
        let mut previous: Option<Vec<McpTool>> = None;
        let mut published: Option<Arc<ToolSourceSet>> = None;
        let mut generation = connection.generation();
        'discover: loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if let Some(credential) = credential.as_mut() {
                credential.borrow_and_update();
            }
            let _ = state.borrow_and_update();
            let refused = match connection.tools(&cancel).await {
                Err(McpServerError::AuthRequired { expired }) => Some(expired),
                Err(McpServerError::InsufficientScope(_)) => Some(false),
                result => {
                    let tools = match result {
                        Ok(tools) => tools,
                        Err(error) => {
                            if matches!(error, McpServerError::Closed) {
                                return Err(McpError::Unavailable);
                            }
                            if matches!(error, McpServerError::Cancelled) {
                                return if cancel.is_cancelled() {
                                    Ok(())
                                } else {
                                    Err(McpError::Unavailable)
                                };
                            }
                            if connection.retirement().is_some() {
                                return Err(McpError::Unavailable);
                            }
                            let message = connection.failure().unwrap_or_else(|| error.to_string());
                            let set = published.clone().map(|set| (set, connection.clone()));
                            match connection.state() {
                                McpServerState::Failed => {
                                    owner.publish(
                                        &id,
                                        set,
                                        McpSourceState::Failed { message },
                                        &cancel,
                                    );
                                    wait_for_attempt(
                                        &cancel,
                                        &mut state,
                                        &mut changed,
                                        &mut credential,
                                        true,
                                    )
                                    .await?;
                                    continue 'discover;
                                }
                                McpServerState::Disconnected => {
                                    owner.publish(
                                        &id,
                                        set,
                                        McpSourceState::Disconnected { message },
                                        &cancel,
                                    );
                                    wait_for_attempt(
                                        &cancel,
                                        &mut state,
                                        &mut changed,
                                        &mut credential,
                                        false,
                                    )
                                    .await?;
                                    continue 'discover;
                                }
                                _ => return Err(error.into()),
                            }
                        }
                    };
                    if matches!(connection.state(), McpServerState::Closed)
                        || connection.retirement().is_some()
                    {
                        return Err(McpError::Unavailable);
                    }
                    let current = connection.generation();
                    if previous.as_ref() != Some(&tools) || current != generation {
                        let version = uuid::Uuid::new_v4().to_string();
                        let set = Arc::new(ToolSourceSet {
                            key: format!("mcp:{id}"),
                            version: version.clone(),
                            tools: tools
                                .iter()
                                .filter(|tool| model_visible(tool))
                                .map(|tool| {
                                    contribution(
                                        &id,
                                        tool,
                                        connection.clone(),
                                        owner.stopped.clone(),
                                        McpToolStorage {
                                            files: owner.files.clone(),
                                            image_decode_budget: owner.image_decode_budget.clone(),
                                            max_inline_text_bytes: owner.max_inline_text_bytes,
                                            session_id: owner.session_id.clone(),
                                        },
                                        McpToolProvenance {
                                            origin: McpToolOrigin {
                                                source: tool_source(source),
                                                server: id.clone(),
                                                tool: tool.name.clone(),
                                                owner: None,
                                            },
                                            owner: None,
                                        },
                                    )
                                })
                                .collect(),
                        });
                        owner.publish(
                            &id,
                            Some((set.clone(), connection.clone())),
                            McpSourceState::Ready { version },
                            &cancel,
                        );
                        published = Some(set);
                        previous = Some(tools);
                        generation = current;
                    }
                    loop {
                        if connection.retirement().is_some() {
                            return Err(McpError::Unavailable);
                        }
                        let current = *state.borrow_and_update();
                        match current {
                            McpServerState::Closed => return Err(McpError::Unavailable),
                            McpServerState::AuthRequired { expired } => break Some(expired),
                            McpServerState::Failed => {
                                let message = connection
                                    .failure()
                                    .unwrap_or_else(|| "MCP connection failed".into());
                                owner.publish(
                                    &id,
                                    published.clone().map(|set| (set, connection.clone())),
                                    McpSourceState::Failed { message },
                                    &cancel,
                                );
                                wait_for_attempt(
                                    &cancel,
                                    &mut state,
                                    &mut changed,
                                    &mut credential,
                                    true,
                                )
                                .await?;
                                continue 'discover;
                            }
                            McpServerState::Disconnected => {
                                let message = connection
                                    .failure()
                                    .unwrap_or_else(|| "MCP connection closed".into());
                                owner.publish(
                                    &id,
                                    published.clone().map(|set| (set, connection.clone())),
                                    McpSourceState::Disconnected { message },
                                    &cancel,
                                );
                                wait_for_attempt(
                                    &cancel,
                                    &mut state,
                                    &mut changed,
                                    &mut credential,
                                    false,
                                )
                                .await?;
                                continue 'discover;
                            }
                            _ => {}
                        }
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Ok(()),
                            result = state.changed() => {
                                if result.is_err() {
                                    return Err(McpError::Unavailable);
                                }
                            },
                            result = changed.changed() => {
                                if result.is_err() {
                                    return Err(McpError::Unavailable);
                                }
                                continue 'discover;
                            },
                            usable = credential_change(credential.as_mut()) => {
                                if !usable? {
                                    continue 'discover;
                                }
                            },
                        }
                    }
                }
            };
            if let Some(expired) = refused {
                owner.publish(&id, None, McpSourceState::AuthRequired { expired }, &cancel);
                previous = None;
                published = None;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(()),
                    result = credential_change(credential.as_mut()) => { result?; }
                }
            }
        }
    }
    .await;
    let retirement = held.take().and_then(|held| held.retirement());
    if result.is_err() && !cancel.is_cancelled() {
        lease.release();
    }
    match (result, retirement) {
        (Ok(()), _) => {}
        (Err(_), Some(ConnectionRetirement::Withdrawn)) | (Err(McpError::Disabled), _) => {
            owner.publish(&id, None, McpSourceState::Disabled, &cancel);
            cancel.cancel();
        }
        (Err(_), Some(ConnectionRetirement::TargetChanged)) => {
            owner.publish(&id, None, McpSourceState::Connecting, &cancel);
            cancel.cancel();
        }
        (Err(_), Some(ConnectionRetirement::TargetUnavailable(message))) => {
            owner.publish(&id, None, McpSourceState::Failed { message }, &cancel);
            cancel.cancel();
        }
        (Err(error), None) => owner.publish(
            &id,
            None,
            McpSourceState::Failed {
                message: error.to_string(),
            },
            &cancel,
        ),
    }
}

async fn wait_for_attempt(
    cancel: &CancellationToken,
    state: &mut watch::Receiver<McpServerState>,
    changed: &mut watch::Receiver<u64>,
    credential: &mut Option<watch::Receiver<bool>>,
    after_cooldown: bool,
) -> std::result::Result<(), McpError> {
    if after_cooldown && !matches!(*state.borrow_and_update(), McpServerState::Failed) {
        return Ok(());
    }
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            result = state.changed() => {
                if result.is_err() {
                    return Err(McpError::Unavailable);
                }
                return Ok(());
            }
            result = changed.changed() => {
                if result.is_err() {
                    return Err(McpError::Unavailable);
                }
                return Ok(());
            }
            usable = credential_change(credential.as_mut()) => {
                if usable? {
                    return Ok(());
                }
            }
        }
    }
}

async fn credential_change(
    credential: Option<&mut watch::Receiver<bool>>,
) -> Result<bool, McpError> {
    let Some(credential) = credential else {
        return std::future::pending().await;
    };
    credential
        .changed()
        .await
        .map_err(|_| McpError::Unavailable)?;
    Ok(*credential.borrow_and_update())
}

fn published_tool(definition: &ToolDefinition) -> Option<PublishedTool> {
    let metadata = definition.metadata.as_ref()?;
    Some(PublishedTool {
        server: metadata.mcp_server_id.clone()?,
        name: metadata.mcp_original_tool_name.clone()?,
    })
}

fn model_visible(tool: &McpTool) -> bool {
    tool.ui
        .as_ref()
        .is_none_or(|ui| ui.allows(ToolScope::Model))
}

fn tool_source(source: McpSource) -> McpToolSource {
    match source {
        McpSource::User => McpToolSource::User,
        McpSource::Project(_) => McpToolSource::Project,
        McpSource::Plugins => McpToolSource::Plugin,
    }
}

pub(super) struct McpToolStorage {
    pub(super) files: Option<Arc<dim_agent_capabilities::host::SessionFiles>>,
    pub(super) image_decode_budget:
        Arc<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>,
    pub(super) max_inline_text_bytes: usize,
    pub(super) session_id: String,
}

pub(super) fn contribution(
    id: &str,
    tool: &McpTool,
    connection: Arc<McpConnection>,
    stopped: CancellationToken,
    storage: McpToolStorage,
    provenance: McpToolProvenance,
) -> Arc<ToolContribution> {
    let name = dim_agent_capabilities::tool_registry::mcp_names::mint(
        &provenance.origin.server,
        id,
        &tool.name,
    );
    Arc::new(ToolContribution {
        definition: ToolDefinition {
            name,
            description: tool.description.clone().unwrap_or_default(),
            input_schema: tool.input_schema.clone(),
            source: ToolSource::Dynamic,
            risk: None,
            file_changes: None,
            metadata: Some(ToolMetadata {
                mcp_server_id: Some(id.into()),
                mcp_original_tool_name: Some(tool.name.clone()),
                ..Default::default()
            }),
        },
        handler: Arc::new(McpToolHandler {
            files: storage.files,
            image_decode_budget: storage.image_decode_budget,
            max_inline_text_bytes: storage.max_inline_text_bytes,
            session_id: storage.session_id,
            server: id.to_owned(),
            connection,
            original: tool.name.clone(),
            read_only: tool.read_only,
            provenance,
            stopped,
        }),
    })
}

struct McpToolHandler {
    files: Option<Arc<dim_agent_capabilities::host::SessionFiles>>,
    image_decode_budget: Arc<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>,
    max_inline_text_bytes: usize,
    session_id: String,
    server: String,
    connection: Arc<McpConnection>,
    original: String,
    read_only: bool,
    provenance: McpToolProvenance,
    stopped: CancellationToken,
}
impl ToolHandler for McpToolHandler {
    fn mcp_origin(&self) -> Option<McpToolOrigin> {
        Some(self.provenance.origin.clone())
    }
    fn mcp_owner(&self) -> Option<McpBindingOwner> {
        self.provenance.owner.clone()
    }
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        if self.read_only {
            ToolConcurrency::Concurrent
        } else {
            ToolConcurrency::Exclusive
        }
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if self.stopped.is_cancelled() {
                return Err(HostError::Cancelled("MCP Session closed".into()));
            }
            let cancel = cancel.child_token();
            let origin = super::elicitation::CallOrigin {
                branch_id: context.branch_id,
                call_id: call.id,
                tool_name: self.original.clone(),
                cancel: cancel.clone(),
            };
            let operation = self.connection.call_with_origin(
                self.original.clone(),
                call.input,
                origin,
                &cancel,
            );
            tokio::pin!(operation);
            let result = tokio::select! {
                biased;
                _ = self.stopped.cancelled() => { cancel.cancel(); operation.await },
                result = &mut operation => result,
            };
            let server = &self.server;
            let refused = |text: String| {
                Ok(ToolResult {
                    content: ToolContent::Text(text),
                    is_error: Some(true),
                    ..ToolResult::default()
                })
            };
            match result {
                Err(McpServerError::AuthRequired { .. }) => refused(format!(
                    "The MCP server \"{server}\" requires the user to sign in. Ask the user to sign in to it with /mcp."
                )),
                Err(McpServerError::InsufficientScope(scopes)) => refused(format!(
                    "The MCP server \"{server}\" needs additional permissions for this tool{}. Ask the user to sign in to it again with /mcp.",
                    if scopes.is_empty() {
                        String::new()
                    } else {
                        format!(" ({scopes})")
                    }
                )),
                Err(error @ (McpServerError::Cancelled | McpServerError::Closed)) => {
                    Err(HostError::Cancelled(error.to_string()))
                }
                Err(other) => Err(HostError::failed(other.to_string())),
                Ok(mut result) => {
                    if let Some(files) = &self.files {
                        dim_agent_capabilities::file_storage::session_files::store_result(
                            files,
                            &self.session_id,
                            &mut result,
                            &self.image_decode_budget,
                            &cancel,
                        )
                        .await?;
                    }
                    offload_oversized_text(
                        self.files.as_deref(),
                        &self.session_id,
                        &self.original,
                        self.max_inline_text_bytes,
                        &mut result,
                        &cancel,
                    )
                    .await?;
                    Ok(result)
                }
            }
        })
    }
}

enum ContentSegment {
    Text(String),
    Image(dim_agent_types::ImageSource),
}

enum OffloadLocation {
    SinglePart {
        part_index: usize,
        start_line: u64,
        end_line: u64,
    },
    MultiPart {
        first_part: usize,
        last_part: usize,
    },
}

struct StoredPart {
    blob_ref: String,
    bytes: usize,
    lines: u64,
}

struct WrappedSpan {
    part_index: usize,
    start_line: u64,
    end_line: u64,
    original_bytes: usize,
    continues_in_next_part: bool,
}

struct PreparedText {
    stored: String,
    wrapped_ranges: Vec<(u64, u64, usize)>,
}

fn offload_file_name(tool_name: &str, part: Option<usize>) -> String {
    let suffix = match part {
        Some(part) => format!("-p{part}.txt"),
        None => ".txt".to_owned(),
    };
    let max_base = 64usize.saturating_sub("mcp-".len() + suffix.len());
    let safe: String = tool_name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                byte as char
            } else {
                '_'
            }
        })
        .take(max_base)
        .collect();
    let trimmed = safe.trim_matches('_');
    if trimmed.is_empty() {
        format!("mcp-output{suffix}")
    } else {
        format!("mcp-{trimmed}{suffix}")
    }
}

fn line_count(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let newlines = text.bytes().filter(|&byte| byte == b'\n').count() as u64;
    if text.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

fn wrap_long_lines(text: &str, max_line_bytes: usize) -> PreparedText {
    let max_line_bytes = max_line_bytes.max(4);
    if !text.split('\n').any(|line| line.len() > max_line_bytes) {
        return PreparedText {
            stored: text.to_owned(),
            wrapped_ranges: Vec::new(),
        };
    }
    let mut stored = String::with_capacity(text.len() + text.len() / max_line_bytes + 1);
    let mut wrapped_ranges = Vec::new();
    let mut current_line = 1u64;
    for raw_line in text.split_inclusive('\n') {
        let (body, has_nl) = match raw_line.strip_suffix('\n') {
            Some(stripped) => (stripped, true),
            None => (raw_line, false),
        };
        if body.len() <= max_line_bytes {
            stored.push_str(body);
            if has_nl {
                stored.push('\n');
            }
            current_line += 1;
        } else {
            let start_line = current_line;
            let mut rest = body;
            while rest.len() > max_line_bytes {
                let mut cut = rest.floor_char_boundary(max_line_bytes);
                if cut > 1 && rest.as_bytes()[cut - 1] == b'\r' {
                    cut -= 1;
                }
                if cut == 0 {
                    cut = rest.ceil_char_boundary(1);
                }
                stored.push_str(&rest[..cut]);
                stored.push('\n');
                rest = &rest[cut..];
                current_line += 1;
            }
            stored.push_str(rest);
            if has_nl {
                stored.push('\n');
            }
            let end_line = current_line;
            current_line += 1;
            wrapped_ranges.push((start_line, end_line, body.len()));
        }
    }
    PreparedText {
        stored,
        wrapped_ranges,
    }
}

fn split_utf8_chunks(mut text: &str, max_bytes: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    while text.len() > max_bytes {
        let bound = text.floor_char_boundary(max_bytes);
        let split = text[..bound]
            .rfind('\n')
            .map(|pos| pos + 1)
            .filter(|&pos| pos > 0)
            .unwrap_or(bound);
        chunks.push(&text[..split]);
        text = &text[split..];
    }
    if !text.is_empty() {
        chunks.push(text);
    }
    chunks
}

fn truncate_error_reason(message: &str) -> String {
    const MAX_REASON_BYTES: usize = 64;
    let first_line = message.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return "storage error".to_owned();
    }
    if first_line.len() <= MAX_REASON_BYTES {
        first_line.to_owned()
    } else {
        let cut = first_line.floor_char_boundary(MAX_REASON_BYTES.saturating_sub(3));
        format!("{}...", &first_line[..cut])
    }
}

fn format_line_range(start_line: u64, end_line: u64) -> String {
    if start_line == end_line {
        format!("line {start_line}")
    } else {
        format!("lines {start_line}-{end_line}")
    }
}

fn estimate_offload_header_bytes(
    seg_len: usize,
    first_offloaded: bool,
    has_long_line: bool,
    single_file_name_len: usize,
    max_part_bytes: usize,
) -> usize {
    let est_parts = seg_len.div_ceil(max_part_bytes).max(1);
    if est_parts > 1 {
        112 + est_parts * (96 + single_file_name_len + 8)
    } else if first_offloaded {
        152 + single_file_name_len + if has_long_line { 32 } else { 0 }
    } else {
        64
    }
}

fn build_offload_index(
    segments: &[ContentSegment],
    locations: &[Option<OffloadLocation>],
    wrapped_spans: &[WrappedSpan],
    include_blocks: bool,
    total_parts: usize,
    part_shift: usize,
    part0_line_shift: u64,
) -> (String, u64) {
    let mut lines = Vec::new();
    lines.push("[mcp-offload-index]".to_owned());
    if include_blocks {
        let mut image_no = 0usize;
        for (idx, seg) in segments.iter().enumerate() {
            let block_no = idx + 1;
            match seg {
                ContentSegment::Image(_) => {
                    image_no += 1;
                    lines.push(format!("block {block_no} image#{image_no}"));
                }
                ContentSegment::Text(text) => {
                    let bytes = text.len();
                    let entry = match &locations[idx] {
                        Some(OffloadLocation::SinglePart {
                            part_index,
                            start_line,
                            end_line,
                        }) => {
                            let shifted_part = part_index + part_shift;
                            let shift = if shifted_part == 0 {
                                part0_line_shift
                            } else {
                                0
                            };
                            let range = format_line_range(start_line + shift, end_line + shift);
                            if total_parts > 1 {
                                format!(
                                    "block {block_no} text ({bytes} bytes): part {} {range}",
                                    shifted_part + 1,
                                )
                            } else {
                                format!("block {block_no} text ({bytes} bytes): {range}")
                            }
                        }
                        Some(OffloadLocation::MultiPart {
                            first_part,
                            last_part,
                        }) => format!(
                            "block {block_no} text ({bytes} bytes): parts {}-{}",
                            first_part + part_shift + 1,
                            last_part + part_shift + 1,
                        ),
                        None => format!("block {block_no} text ({bytes} bytes): inline"),
                    };
                    lines.push(entry);
                }
            }
        }
    }
    for span in wrapped_spans {
        let shifted_part = span.part_index + part_shift;
        let shift = if shifted_part == 0 {
            part0_line_shift
        } else {
            0
        };
        let range = format_line_range(span.start_line + shift, span.end_line + shift);
        let cont = if span.continues_in_next_part {
            format!("; continues in part {}", shifted_part + 2)
        } else {
            String::new()
        };
        let line = if total_parts > 1 {
            format!(
                "wrapped part {} {range} (join without newline; {} bytes{cont})",
                shifted_part + 1,
                span.original_bytes,
            )
        } else {
            format!(
                "wrapped {range} (join without newline; {} bytes{cont})",
                span.original_bytes,
            )
        };
        lines.push(line);
    }
    let count = lines.len() as u64;
    let mut text = lines.join("\n");
    text.push('\n');
    (text, count)
}

fn append_parts_list(
    out: &mut String,
    stored_parts: &[Option<StoredPart>],
    announced_parts: &mut [bool],
    range: std::ops::RangeInclusive<usize>,
    span_total: usize,
) {
    for (offset, part_idx) in range.enumerate() {
        if let Some(part) = &stored_parts[part_idx] {
            announced_parts[part_idx] = true;
            out.push_str(&format!(
                "\n- part {}/{span_total} ({} bytes, {} lines): {}",
                offset + 1,
                part.bytes,
                part.lines,
                part.blob_ref,
            ));
        }
    }
}

async fn offload_oversized_text(
    files: Option<&dim_agent_capabilities::host::SessionFiles>,
    session_id: &str,
    tool_name: &str,
    max_inline_text_bytes: usize,
    result: &mut ToolResult,
    cancel: &CancellationToken,
) -> std::result::Result<(), HostError> {
    offload_oversized_text_with_part_limit(
        files,
        session_id,
        tool_name,
        max_inline_text_bytes,
        crate::storage::MAX_SESSION_FILE_BYTES,
        result,
        cancel,
    )
    .await
}

async fn offload_oversized_text_with_part_limit(
    files: Option<&dim_agent_capabilities::host::SessionFiles>,
    session_id: &str,
    tool_name: &str,
    max_inline_text_bytes: usize,
    max_part_bytes: usize,
    result: &mut ToolResult,
    cancel: &CancellationToken,
) -> std::result::Result<(), HostError> {
    let max_line_bytes = MAX_STORED_LINE_BYTES.min(max_part_bytes).max(4);
    let (mut segments, was_single_text) = match &mut result.content {
        ToolContent::Text(text) => {
            if text.len() <= max_inline_text_bytes {
                return Ok(());
            }
            (vec![ContentSegment::Text(std::mem::take(text))], true)
        }
        ToolContent::Blocks(blocks) => {
            let mut total_text_bytes = 0usize;
            let mut prev_was_text = false;
            for block in blocks.iter() {
                match block {
                    ToolContentBlock::Text { text } => {
                        if prev_was_text {
                            total_text_bytes = total_text_bytes.saturating_add(1);
                        }
                        total_text_bytes = total_text_bytes.saturating_add(text.len());
                        prev_was_text = true;
                    }
                    ToolContentBlock::Image { .. } => {
                        prev_was_text = false;
                    }
                }
            }
            if total_text_bytes <= max_inline_text_bytes {
                return Ok(());
            }
            let mut segments: Vec<ContentSegment> = Vec::with_capacity(blocks.len());
            for block in std::mem::take(blocks) {
                match block {
                    ToolContentBlock::Text { text } => match segments.last_mut() {
                        Some(ContentSegment::Text(existing)) => {
                            existing.push('\n');
                            existing.push_str(&text);
                        }
                        _ => segments.push(ContentSegment::Text(text)),
                    },
                    ToolContentBlock::Image { source } => {
                        segments.push(ContentSegment::Image(source));
                    }
                }
            }
            (segments, false)
        }
    };

    let mut ranked_text: Vec<(usize, usize, bool)> = segments
        .iter()
        .enumerate()
        .filter_map(|(idx, seg)| match seg {
            ContentSegment::Text(text) if !text.is_empty() => {
                let has_long_line = text.split('\n').any(|line| line.len() > max_line_bytes);
                Some((idx, text.len(), has_long_line))
            }
            _ => None,
        })
        .collect();
    ranked_text.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let total_text_bytes: usize = ranked_text.iter().map(|(_, len, _)| *len).sum();
    let total_text_segments = ranked_text.len();
    let image_count = segments
        .iter()
        .filter(|seg| matches!(seg, ContentSegment::Image(_)))
        .count();
    let single_file_name_len = offload_file_name(tool_name, None).len();
    let mut offloaded = vec![false; segments.len()];
    let mut kept_inline_bytes = total_text_bytes;
    let mut est_header_bytes = 0usize;
    let mut offloaded_count = 0usize;
    for &(idx, len, has_long_line) in &ranked_text {
        if offloaded_count > 0
            && kept_inline_bytes.saturating_add(est_header_bytes) <= max_inline_text_bytes
        {
            break;
        }
        offloaded[idx] = true;
        kept_inline_bytes = kept_inline_bytes.saturating_sub(len);
        est_header_bytes = est_header_bytes.saturating_add(estimate_offload_header_bytes(
            len,
            offloaded_count == 0,
            has_long_line,
            single_file_name_len,
            max_part_bytes,
        ));
        offloaded_count += 1;
    }

    let use_compact_index = offloaded_count > 1
        && kept_inline_bytes.saturating_add(est_header_bytes) > max_inline_text_bytes;
    if use_compact_index {
        for &(idx, _, _) in &ranked_text {
            offloaded[idx] = true;
        }
        kept_inline_bytes = 0;
    }

    let mut parts: Vec<String> = Vec::new();
    let mut current_part = String::new();
    let mut current_line = 1u64;
    let mut locations: Vec<Option<OffloadLocation>> = std::iter::repeat_with(|| None)
        .take(segments.len())
        .collect();
    let mut wrapped_spans: Vec<WrappedSpan> = Vec::new();

    for (idx, seg) in segments.iter().enumerate() {
        if !offloaded[idx] {
            continue;
        }
        let ContentSegment::Text(raw_text) = seg else {
            continue;
        };
        let prepared = wrap_long_lines(raw_text, max_line_bytes);
        if prepared.stored.len() <= max_part_bytes {
            let sep = usize::from(!current_part.is_empty() && !current_part.ends_with('\n'));
            if !current_part.is_empty()
                && current_part
                    .len()
                    .saturating_add(sep)
                    .saturating_add(prepared.stored.len())
                    > max_part_bytes
            {
                parts.push(std::mem::take(&mut current_part));
                current_line = 1;
            }
            if !current_part.is_empty() && !current_part.ends_with('\n') {
                current_part.push('\n');
            }
            let part_index = parts.len();
            let start_line = current_line;
            let lines = line_count(&prepared.stored);
            let end_line = start_line.saturating_add(lines.saturating_sub(1));
            for (rel_start, rel_end, original_bytes) in prepared.wrapped_ranges {
                wrapped_spans.push(WrappedSpan {
                    part_index,
                    start_line: start_line + rel_start - 1,
                    end_line: start_line + rel_end - 1,
                    original_bytes,
                    continues_in_next_part: false,
                });
            }
            current_part.push_str(&prepared.stored);
            current_line = current_line.saturating_add(lines);
            locations[idx] = Some(OffloadLocation::SinglePart {
                part_index,
                start_line,
                end_line,
            });
        } else {
            if !current_part.is_empty() {
                parts.push(std::mem::take(&mut current_part));
                current_line = 1;
            }
            let first_part = parts.len();
            let mut seg_line_offset = 1u64;
            for chunk in split_utf8_chunks(&prepared.stored, max_part_bytes) {
                let part_index = parts.len();
                let chunk_lines = line_count(chunk);
                let chunk_end_line = seg_line_offset + chunk_lines - 1;
                for &(rel_start, rel_end, original_bytes) in &prepared.wrapped_ranges {
                    if rel_end >= seg_line_offset && rel_start <= chunk_end_line {
                        let local_start = rel_start.saturating_sub(seg_line_offset) + 1;
                        let local_end = rel_end.min(chunk_end_line) - seg_line_offset + 1;
                        wrapped_spans.push(WrappedSpan {
                            part_index,
                            start_line: local_start,
                            end_line: local_end,
                            original_bytes,
                            continues_in_next_part: rel_end > chunk_end_line,
                        });
                    }
                }
                parts.push(chunk.to_owned());
                seg_line_offset += chunk_lines;
            }
            let last_part = parts.len() - 1;
            locations[idx] = Some(OffloadLocation::MultiPart {
                first_part,
                last_part,
            });
        }
    }
    if !current_part.is_empty() {
        parts.push(current_part);
    }

    let has_index = use_compact_index || !wrapped_spans.is_empty();
    let mut index_line_count = 0u64;
    let mut index_part_count = 0usize;
    let mut index_preview_text = String::new();
    if has_index {
        let content_parts_len = parts.len();
        let raw_index_lines =
            1u64 + if use_compact_index {
                segments.len() as u64
            } else {
                0
            } + wrapped_spans.len() as u64;
        let (inline_index, inline_lines) = build_offload_index(
            &segments,
            &locations,
            &wrapped_spans,
            use_compact_index,
            content_parts_len,
            0,
            raw_index_lines,
        );
        if !parts.is_empty() && inline_index.len().saturating_add(parts[0].len()) <= max_part_bytes
        {
            index_line_count = inline_lines;
            index_preview_text = inline_index.clone();
            let mut combined_part0 = String::with_capacity(inline_index.len() + parts[0].len());
            combined_part0.push_str(&inline_index);
            combined_part0.push_str(&parts[0]);
            parts[0] = combined_part0;
            for loc in locations.iter_mut().flatten() {
                if let OffloadLocation::SinglePart {
                    part_index: 0,
                    start_line,
                    end_line,
                } = loc
                {
                    *start_line += inline_lines;
                    *end_line += inline_lines;
                }
            }
        } else {
            let mut part_shift = 1usize;
            let (mut separate_index, mut separate_lines) = build_offload_index(
                &segments,
                &locations,
                &wrapped_spans,
                use_compact_index,
                content_parts_len + part_shift,
                part_shift,
                0,
            );
            let mut index_chunks: Vec<String> = split_utf8_chunks(&separate_index, max_part_bytes)
                .into_iter()
                .map(str::to_owned)
                .collect();
            if index_chunks.len() != part_shift {
                part_shift = index_chunks.len();
                let rebuilt = build_offload_index(
                    &segments,
                    &locations,
                    &wrapped_spans,
                    use_compact_index,
                    content_parts_len + part_shift,
                    part_shift,
                    0,
                );
                separate_index = rebuilt.0;
                separate_lines = rebuilt.1;
                index_chunks = split_utf8_chunks(&separate_index, max_part_bytes)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
            }
            index_line_count = separate_lines;
            index_part_count = index_chunks.len();
            index_preview_text = separate_index;
            let shift = index_chunks.len();
            for loc in locations.iter_mut().flatten() {
                match loc {
                    OffloadLocation::SinglePart { part_index, .. } => {
                        *part_index += shift;
                    }
                    OffloadLocation::MultiPart {
                        first_part,
                        last_part,
                    } => {
                        *first_part += shift;
                        *last_part += shift;
                    }
                }
            }
            index_chunks.append(&mut parts);
            parts = index_chunks;
        }
    }

    let total_parts = parts.len();
    let mut stored_parts: Vec<Option<StoredPart>> = Vec::with_capacity(total_parts);
    stored_parts.resize_with(total_parts, || None);
    let mut storage_error: Option<String> = None;
    if let Some(files) = files {
        for (part_index, part_text) in parts.into_iter().enumerate() {
            let part_no = (total_parts > 1).then_some(part_index + 1);
            let file_name = offload_file_name(tool_name, part_no);
            let bytes = part_text.len();
            let lines = line_count(&part_text);
            match AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(files)
                .put(
                    session_id.to_owned(),
                    file_name.clone(),
                    part_text.into_bytes(),
                    cancel.clone(),
                )
                .await
            {
                Ok(stored) => {
                    let blob_ref = format!(
                        "{}session-files/{}/{}",
                        dim_agent_capabilities::host::BLOB_REF_PREFIX,
                        stored.file_id,
                        file_name,
                    );
                    stored_parts[part_index] = Some(StoredPart {
                        blob_ref,
                        bytes,
                        lines,
                    });
                }
                Err(error) => {
                    if error.code == dim_agent_capabilities::host::SessionFileErrorCode::Cancelled
                        || cancel.is_cancelled()
                    {
                        return Err(HostError::Cancelled(error.message));
                    }
                    storage_error = Some(truncate_error_reason(&error.message));
                    break;
                }
            }
        }
    } else {
        storage_error = Some("session file storage unavailable".to_owned());
    }

    const PREVIEW_PREFIX: &str = "\nPreview:\n";
    let upstream_is_error = result.is_error == Some(true);
    let outcome_label = if upstream_is_error {
        "MCP tool error"
    } else {
        "MCP tool succeeded"
    };
    let has_wrapped = !wrapped_spans.is_empty();

    if use_compact_index {
        let saved_count = stored_parts.iter().filter(|part| part.is_some()).count();
        let mut announced_parts = vec![false; total_parts];
        let index_range = format_line_range(1, index_line_count);
        let wrapped_note = if has_wrapped { ", wrapped" } else { "" };
        let mut summary = if saved_count == 0 {
            let reason = storage_error.as_deref().unwrap_or("storage error");
            format!(
                "{outcome_label} ({total_text_bytes} bytes, {total_text_segments} texts, {image_count} images); offload failed ({reason}); truncated inline."
            )
        } else if total_parts == 1 {
            let part = stored_parts[0].as_ref().unwrap();
            format!(
                "MCP output ({total_text_bytes} bytes) saved to {} ({total_text_segments} texts, {image_count} images{wrapped_note}; index {index_range}; read with offset/limit).",
                part.blob_ref,
            )
        } else if saved_count == total_parts {
            let mut text = format!(
                "MCP output ({total_text_bytes} bytes, {total_text_segments} texts, {image_count} images{wrapped_note}; index in part 1 {index_range}) saved in {total_parts} parts (read with offset/limit):"
            );
            append_parts_list(
                &mut text,
                &stored_parts,
                &mut announced_parts,
                0..=(total_parts - 1),
                total_parts,
            );
            text
        } else {
            let reason = storage_error.as_deref().unwrap_or("storage error");
            let mut text = format!(
                "{outcome_label} ({total_text_bytes} bytes, {total_text_segments} texts, {image_count} images); offload failed after {saved_count}/{total_parts} parts ({reason}); saved parts:"
            );
            append_parts_list(
                &mut text,
                &stored_parts,
                &mut announced_parts,
                0..=(total_parts - 1),
                total_parts,
            );
            text
        };

        let remaining_preview = max_inline_text_bytes
            .saturating_sub(summary.len())
            .min(OFFLOAD_PREVIEW_MAX_BYTES);
        if remaining_preview > PREVIEW_PREFIX.len() {
            let allowed = remaining_preview - PREVIEW_PREFIX.len();
            let preview_source = if saved_count > 0 && !index_preview_text.is_empty() {
                index_preview_text.as_str()
            } else {
                segments
                    .iter()
                    .find_map(|seg| match seg {
                        ContentSegment::Text(text) if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or("")
            };
            let preview = &preview_source
                [..preview_source.floor_char_boundary(allowed.min(preview_source.len()))];
            if !preview.is_empty() {
                summary.push_str(PREVIEW_PREFIX);
                summary.push_str(preview);
            }
        }

        let mut rebuilt = Vec::with_capacity(image_count + 1);
        rebuilt.push(ToolContentBlock::Text { text: summary });
        for seg in segments.drain(..) {
            if let ContentSegment::Image(source) = seg {
                rebuilt.push(ToolContentBlock::Image { source });
            }
        }
        result.content = ToolContent::Blocks(rebuilt);
        return Ok(());
    }

    let offloaded_entries: Vec<(usize, &OffloadLocation)> = locations
        .iter()
        .enumerate()
        .filter_map(|(idx, loc)| loc.as_ref().map(|loc| (idx, loc)))
        .collect();
    let multiple_offloaded = offloaded_entries.len() > 1;
    let mut announced_parts = vec![false; total_parts];
    let mut headers: Vec<String> = Vec::with_capacity(offloaded_entries.len());
    let index_note = if has_index && index_part_count == 0 {
        format!(
            ", wrapped; index {}",
            format_line_range(1, index_line_count)
        )
    } else if has_index {
        let index_refs = (0..index_part_count)
            .filter_map(|idx| stored_parts[idx].as_ref().map(|p| p.blob_ref.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        if index_refs.is_empty() {
            ", wrapped".to_owned()
        } else {
            format!(", wrapped; index: {index_refs}")
        }
    } else {
        String::new()
    };

    for &(seg_idx, location) in &offloaded_entries {
        let ContentSegment::Text(text) = &segments[seg_idx] else {
            continue;
        };
        let seg_bytes = text.len();
        let header = match *location {
            OffloadLocation::SinglePart {
                part_index,
                start_line,
                end_line,
            } => {
                if let Some(part) = &stored_parts[part_index] {
                    let range = format_line_range(start_line, end_line);
                    if !announced_parts[part_index] {
                        announced_parts[part_index] = true;
                        if total_parts > 1 {
                            format!(
                                "MCP output ({seg_bytes} bytes) saved to part {}/{total_parts} {} ({range}{index_note}; read with offset/limit).",
                                part_index + 1,
                                part.blob_ref,
                            )
                        } else if !multiple_offloaded {
                            format!(
                                "MCP output ({seg_bytes} bytes) saved to {} ({} lines{index_note}; read with offset/limit).",
                                part.blob_ref, part.lines,
                            )
                        } else {
                            format!(
                                "MCP output ({seg_bytes} bytes) saved to {} ({range}{index_note}; read with offset/limit).",
                                part.blob_ref,
                            )
                        }
                    } else if total_parts == 1 {
                        format!("MCP output ({seg_bytes} bytes): {range} of above file.")
                    } else {
                        format!(
                            "MCP output ({seg_bytes} bytes): {range} of part {} above.",
                            part_index + 1,
                        )
                    }
                } else {
                    let reason = storage_error.as_deref().unwrap_or("storage error");
                    format!(
                        "{outcome_label} ({seg_bytes} bytes); offload failed ({reason}); truncated inline."
                    )
                }
            }
            OffloadLocation::MultiPart {
                first_part,
                last_part,
            } => {
                let span_total = last_part - first_part + 1;
                let saved_count = (first_part..=last_part)
                    .filter(|&part_idx| stored_parts[part_idx].is_some())
                    .count();
                if saved_count == 0 {
                    let reason = storage_error.as_deref().unwrap_or("storage error");
                    format!(
                        "{outcome_label} ({seg_bytes} bytes); offload failed ({reason}); truncated inline."
                    )
                } else {
                    let mut text = if saved_count == span_total {
                        format!(
                            "MCP output ({seg_bytes} bytes{index_note}) saved in {span_total} parts (read each with offset/limit):"
                        )
                    } else {
                        let reason = storage_error.as_deref().unwrap_or("storage error");
                        format!(
                            "{outcome_label} ({seg_bytes} bytes); offload failed after {saved_count}/{span_total} parts ({reason}); saved parts:"
                        )
                    };
                    append_parts_list(
                        &mut text,
                        &stored_parts,
                        &mut announced_parts,
                        first_part..=last_part,
                        span_total,
                    );
                    text
                }
            }
        };
        headers.push(header);
    }

    let header_bytes: usize = headers.iter().map(String::len).sum();
    let mut remaining_preview = max_inline_text_bytes
        .saturating_sub(kept_inline_bytes.saturating_add(header_bytes))
        .min(OFFLOAD_PREVIEW_MAX_BYTES);
    let slot_total = offloaded_entries.len();
    for (pos, (&(seg_idx, _), header)) in
        offloaded_entries.iter().zip(headers.iter_mut()).enumerate()
    {
        let ContentSegment::Text(text) = &segments[seg_idx] else {
            continue;
        };
        let slots = slot_total - pos;
        let share = remaining_preview / slots;
        if share > PREVIEW_PREFIX.len() {
            let allowed = share - PREVIEW_PREFIX.len();
            let preview = &text[..text.floor_char_boundary(allowed.min(text.len()))];
            if !preview.is_empty() {
                header.push_str(PREVIEW_PREFIX);
                header.push_str(preview);
                remaining_preview =
                    remaining_preview.saturating_sub(PREVIEW_PREFIX.len() + preview.len());
            }
        }
    }

    if was_single_text {
        result.content = ToolContent::Text(headers.pop().unwrap_or_default());
    } else {
        let mut header_iter = headers.into_iter();
        let mut rebuilt = Vec::with_capacity(segments.len());
        for (idx, seg) in segments.drain(..).enumerate() {
            match seg {
                ContentSegment::Image(source) => {
                    rebuilt.push(ToolContentBlock::Image { source });
                }
                ContentSegment::Text(text) => {
                    if offloaded[idx] {
                        rebuilt.push(ToolContentBlock::Text {
                            text: header_iter.next().unwrap_or_default(),
                        });
                    } else {
                        rebuilt.push(ToolContentBlock::Text { text });
                    }
                }
            }
        }
        result.content = ToolContent::Blocks(rebuilt);
    }
    Ok(())
}

#[cfg(test)]
mod offload_tests {
    use super::*;
    use dim_agent_capabilities::host::{
        SessionFileError, SessionFileErrorCode, SessionFiles, SessionFilesService,
        StoredSessionFile,
    };
    use std::{future::Future, path::PathBuf, pin::Pin};

    struct RecordingFiles {
        stored: Mutex<Vec<(String, String, Vec<u8>)>>,
        fail_after: Option<usize>,
    }

    impl SessionFilesService for RecordingFiles {
        fn put(
            &self,
            _: String,
            name: String,
            content: Vec<u8>,
            _: CancellationToken,
        ) -> Pin<
            Box<
                dyn Future<Output = std::result::Result<StoredSessionFile, SessionFileError>>
                    + Send
                    + '_,
            >,
        > {
            let mut guard = self.stored.lock().unwrap();
            if self.fail_after.is_some_and(|limit| guard.len() >= limit) {
                return Box::pin(async {
                    Err(SessionFileError {
                        code: SessionFileErrorCode::Storage,
                        message: "part write failed".into(),
                    })
                });
            }
            let file_id = uuid::Uuid::new_v4().to_string();
            let bytes = content.len() as u64;
            let path = PathBuf::from(&name);
            guard.push((file_id.clone(), name, content));
            Box::pin(async move {
                Ok(StoredSessionFile {
                    file_id,
                    path,
                    bytes,
                })
            })
        }

        fn register(
            &self,
            _: String,
            _: PathBuf,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<(), SessionFileError>> + Send + '_>>
        {
            Box::pin(async { Ok(()) })
        }

        fn owns(
            &self,
            _: String,
            _: PathBuf,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<bool, SessionFileError>> + Send + '_>>
        {
            Box::pin(async { Ok(false) })
        }

        fn owned_paths(
            &self,
            _: String,
        ) -> Pin<
            Box<
                dyn Future<Output = std::result::Result<Vec<PathBuf>, SessionFileError>>
                    + Send
                    + '_,
            >,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[tokio::test]
    async fn payload_above_part_limit_splits_losslessly_and_handles_partial_failure() {
        let payload = (1..=12)
            .map(|line| format!("RECORD-{line:02}: 你好-🦀-0123456789abcdef\n"))
            .collect::<String>()
            + "FINAL-CURSOR: page-999-complete\n";
        assert!(payload.len() > 256);
        let recorder = Arc::new(RecordingFiles {
            stored: Mutex::new(Vec::new()),
            fail_after: None,
        });
        let files = SessionFiles::new(recorder.clone());
        let mut result = ToolResult {
            content: ToolContent::Blocks(vec![ToolContentBlock::Text {
                text: payload.clone(),
            }]),
            is_error: Some(false),
            ..ToolResult::default()
        };
        offload_oversized_text_with_part_limit(
            Some(&files),
            "session-1",
            "dump_api",
            256,
            180,
            &mut result,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        {
            let stored = recorder.stored.lock().unwrap();
            assert!(
                stored.len() >= 3,
                "expected multiple parts: {}",
                stored.len()
            );
            let mut reconstructed = String::new();
            for (index, (_, name, bytes)) in stored.iter().enumerate() {
                assert!(bytes.len() <= 180, "part exceeded limit: {}", bytes.len());
                assert_eq!(name, &format!("mcp-dump_api-p{}.txt", index + 1));
                reconstructed.push_str(std::str::from_utf8(bytes).expect("valid UTF-8 part"));
            }
            assert_eq!(reconstructed, payload);
            let ToolContent::Blocks(blocks) = &result.content else {
                panic!("expected blocks");
            };
            let ToolContentBlock::Text { text } = &blocks[0] else {
                panic!("expected text");
            };
            assert!(text.contains(&format!("saved in {} parts", stored.len())));
            assert!(text.contains("/mcp-dump_api-p1.txt"));
            assert!(text.contains(&format!("/mcp-dump_api-p{}.txt", stored.len())));
            assert!(!text.contains("truncated"));
        }

        let partial = Arc::new(RecordingFiles {
            stored: Mutex::new(Vec::new()),
            fail_after: Some(1),
        });
        let partial_files = SessionFiles::new(partial.clone());
        let mut partial_result = ToolResult {
            content: ToolContent::Blocks(vec![ToolContentBlock::Text { text: payload }]),
            is_error: Some(false),
            ..ToolResult::default()
        };
        offload_oversized_text_with_part_limit(
            Some(&partial_files),
            "session-1",
            "dump_api",
            256,
            180,
            &mut partial_result,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(partial_result.is_error, Some(false));
        let ToolContent::Blocks(partial_blocks) = &partial_result.content else {
            panic!("expected blocks");
        };
        let ToolContentBlock::Text { text: partial_text } = &partial_blocks[0] else {
            panic!("expected text");
        };
        assert!(partial_text.contains("MCP tool succeeded"));
        assert!(partial_text.contains("part write failed"));
        assert!(partial_text.contains("/mcp-dump_api-p1.txt"));
        assert!(!partial_text.contains("/mcp-dump_api-p2.txt"));
    }

    #[tokio::test]
    async fn wrapped_single_line_reconstructs_losslessly_and_dense_1000_captions_stay_bounded() {
        let long_line = format!(
            "{{\"prefix\":\"你好🦀\",\"body\":\"{}\",\"cr\":\"a\rb\",\"cursor\":\"end-42\"}}",
            "x".repeat(MAX_STORED_LINE_BYTES * 5 + 123)
        );
        let mixed = format!("HEADER\n{long_line}\nFOOTER\n");
        assert!(mixed.len() > DEFAULT_MAX_INLINE_TEXT_BYTES);
        let recorder = Arc::new(RecordingFiles {
            stored: Mutex::new(Vec::new()),
            fail_after: None,
        });
        let files = SessionFiles::new(recorder.clone());
        let mut result = ToolResult {
            content: ToolContent::Blocks(vec![ToolContentBlock::Text {
                text: mixed.clone(),
            }]),
            is_error: Some(false),
            ..ToolResult::default()
        };
        offload_oversized_text(
            Some(&files),
            "session-1",
            "compact_json",
            DEFAULT_MAX_INLINE_TEXT_BYTES,
            &mut result,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        {
            let stored = recorder.stored.lock().unwrap();
            assert_eq!(stored.len(), 1);
            let stored_text = std::str::from_utf8(&stored[0].2).unwrap();
            let stored_lines: Vec<&str> = stored_text.lines().collect();
            assert_eq!(stored_lines[0], "[mcp-offload-index]");
            assert!(
                stored_lines[1].starts_with("wrapped lines 4-")
                    && stored_lines[1].contains("join without newline"),
                "{}",
                stored_lines[1]
            );
            for line in &stored_lines[2..] {
                assert!(
                    line.len() <= MAX_STORED_LINE_BYTES,
                    "stored line exceeds bound: {}",
                    line.len()
                );
            }
            assert_eq!(stored_lines[2], "HEADER");
            assert_eq!(*stored_lines.last().unwrap(), "FOOTER");
            let rejoined = stored_lines[3..stored_lines.len() - 1].concat();
            assert_eq!(rejoined, long_line);
        }

        let mut dense_blocks = Vec::with_capacity(2000);
        for i in 1..=1000 {
            dense_blocks.push(ToolContentBlock::Text {
                text: format!("CAPTION-{i:04}: 0123456789abcdef012345"),
            });
            dense_blocks.push(ToolContentBlock::Image {
                source: dim_agent_types::ImageSource {
                    file_id: Some(format!("img-{i}")),
                    source_type: dim_agent_types::ImageSourceType::File,
                    media_type: "image/png".into(),
                    data: None,
                    url: None,
                },
            });
        }
        let dense_recorder = Arc::new(RecordingFiles {
            stored: Mutex::new(Vec::new()),
            fail_after: None,
        });
        let dense_files = SessionFiles::new(dense_recorder.clone());
        let mut dense_result = ToolResult {
            content: ToolContent::Blocks(dense_blocks),
            is_error: Some(false),
            ..ToolResult::default()
        };
        offload_oversized_text(
            Some(&dense_files),
            "session-1",
            "dense_gallery",
            DEFAULT_MAX_INLINE_TEXT_BYTES,
            &mut dense_result,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let ToolContent::Blocks(out_blocks) = &dense_result.content else {
            panic!("expected blocks");
        };
        assert_eq!(out_blocks.len(), 1001);
        let ToolContentBlock::Text { text: summary } = &out_blocks[0] else {
            panic!("expected summary text block");
        };
        assert!(
            summary.len() < 4096,
            "1000 dense captions must stay bounded: {}",
            summary.len()
        );
        assert!(summary.contains("1000 texts, 1000 images"), "{summary}");
        for (idx, block) in out_blocks[1..].iter().enumerate() {
            let expected = format!("img-{}", idx + 1);
            assert!(matches!(
                block,
                ToolContentBlock::Image { source }
                    if source.file_id.as_deref() == Some(expected.as_str())
            ));
        }
        let dense_stored = dense_recorder.stored.lock().unwrap();
        assert_eq!(dense_stored.len(), 1);
        let dense_file = std::str::from_utf8(&dense_stored[0].2).unwrap();
        assert!(dense_file.contains("block 1 text (36 bytes): line 2002"));
        assert!(dense_file.contains("block 2000 image#1000"));
    }
}
