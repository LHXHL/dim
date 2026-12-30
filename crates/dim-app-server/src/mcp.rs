mod auth;
pub mod config;
mod discovery;
mod elicitation;
pub(crate) mod identity;
mod import;
pub(crate) mod management;
mod publication;
#[cfg(feature = "testing")]
pub use auth::testing;
pub use auth::{McpAuth, McpAuthError};
pub use elicitation::{
    ELICITATION_NAMESPACE, ELICITATION_NOTICE_SOURCE, ELICITATION_PENDING,
    ELICITATION_REQUESTED_KIND, ELICITATION_RESOLVED_KIND, ELICITATION_RESPOND,
    ElicitationDecision, ElicitationPrompt, McpElicitation, PendingElicitation,
};
pub(crate) use elicitation::{ElicitationMode, ElicitationResponders};
#[cfg(feature = "testing")]
pub use import::testing as import_testing;
pub mod server;
mod session;
mod temporary;
pub use config::{McpStdioTarget, SESSION_DEFAULT_TARGET};
pub use publication::{McpApplication, McpOwner, McpPublication};
pub use server::McpStdioPolicy;
pub use session::{
    DEFAULT_MAX_INLINE_TEXT_BYTES, McpAppCallResult, McpAppError, McpSession, McpSessionPlugin,
    McpSessionState, McpSourceState, McpStateChanged, McpWidgetResult, install,
    state_changes as session_state_changes,
};

use crate::settings::{Settings, SettingsError, SettingsScope};
use config::{
    McpEntryError, McpPluginDocument, McpPluginServers, McpProjectEnablement, McpSecretEntry,
    McpSecrets, McpServerSettings, McpSettings,
};
use dim_agent_capabilities::file_storage::FileStorage;
use dim_agent_capabilities::host::CredentialVariables;
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use server::{McpServer, McpServerError};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error("empty MCP server id")]
    InvalidId,
    #[error("MCP server is not configured in this source")]
    UnknownServer,
    #[error("{0}")]
    InvalidEntry(#[from] McpEntryError),
    #[error("MCP destination source already has this entry")]
    MoveConflict,
    #[error("MCP move is partial")]
    MovePartial { into_project: bool },
    #[error("MCP secret fields are stored in user scope")]
    CredentialsAreUserScoped,
    #[error("MCP withheld record has no project entry")]
    StaleSecretRecord,
    #[error("MCP import of {id}: {reason}")]
    ImportConflict { id: String, reason: String },
    #[error("MCP import is partial")]
    ImportPartial,
    #[error("MCP server is disabled")]
    Disabled,
    #[error("MCP server Plugin could not be loaded")]
    Unavailable,
    #[error(transparent)]
    Server(#[from] McpServerError),
    #[error(transparent)]
    Auth(#[from] McpAuthError),
    #[error("MCP directory is closed")]
    Closed,
    #[error("MCP operation cancelled")]
    Cancelled,
    #[error("MCP worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
}
pub type Result<T> = std::result::Result<T, McpError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum McpSource {
    User,
    Plugins,
    Project(usize),
}
impl McpSource {
    pub fn scope(self) -> Option<SettingsScope> {
        match self {
            Self::User => Some(SettingsScope::User),
            Self::Project(root) => Some(SettingsScope::Project(root)),
            Self::Plugins => None,
        }
    }
}
impl From<SettingsScope> for McpSource {
    fn from(scope: SettingsScope) -> Self {
        match scope {
            SettingsScope::User => Self::User,
            SettingsScope::Project(root) => Self::Project(root),
        }
    }
}

pub(crate) fn sources_in_precedence(project: Option<usize>) -> impl Iterator<Item = McpSource> {
    [McpSource::User, McpSource::Plugins]
        .into_iter()
        .chain(project.map(McpSource::Project))
}

#[derive(Clone)]
pub struct McpServerEntry {
    pub source: McpSource,
    pub configuration: McpServerSettings,
    pub referenced_variables: BTreeSet<String>,
    pub unset_variables: BTreeSet<String>,
    pub(crate) credential: Option<auth::CredentialKey>,
}
impl McpServerEntry {
    pub fn enabled(&self) -> bool {
        self.configuration.enabled()
    }
}

pub struct McpResolvedEntry {
    pub entry: McpServerEntry,
    pub secret: Option<McpSecretEntry>,
    pub expanded: McpServerSettings,
}

pub(crate) fn daemon_environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

pub struct McpEditableEntry {
    pub configuration: McpServerSettings,
    pub referenced_variables: BTreeSet<String>,
    pub unset_variables: BTreeSet<String>,
    pub revision: Option<String>,
    pub enabled: bool,
    pub secrets_in_user_scope: bool,
    pub secret: Option<McpSecretEntry>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProbe {
    pub status: ProbeStatus,
    pub latency_ms: u64,
    pub tools: Option<Vec<server::McpTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expired: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ProbeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProbeStatus {
    Connected,
    AuthRequired,
    Failed,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeReason {
    Timeout,
    Unavailable,
    Response,
    Cleanup,
}

impl McpProbe {
    fn base(status: ProbeStatus, latency: std::time::Duration) -> Self {
        Self {
            status,
            latency_ms: latency.as_millis() as u64,
            tools: None,
            expired: None,
            missing_scopes: None,
            reason: None,
            message: None,
        }
    }
    fn connected(tools: Vec<server::McpTool>, latency: std::time::Duration) -> Self {
        Self {
            tools: Some(tools),
            ..Self::base(ProbeStatus::Connected, latency)
        }
    }
    fn failed(
        reason: ProbeReason,
        error: server::McpServerError,
        latency: std::time::Duration,
    ) -> Self {
        Self {
            reason: Some(reason),
            message: Some(server::bounded_diagnostic(
                McpError::Server(error).to_string(),
            )),
            ..Self::base(ProbeStatus::Failed, latency)
        }
    }
    fn unresolved(names: &BTreeSet<String>) -> Self {
        let (noun, verb) = if names.len() == 1 {
            ("variable", "is")
        } else {
            ("variables", "are")
        };
        let names = names.iter().cloned().collect::<Vec<_>>().join(", ");
        Self {
            reason: Some(ProbeReason::Unavailable),
            message: Some(server::bounded_diagnostic(format!(
                "environment {noun} {names} {verb} not set"
            ))),
            ..Self::base(ProbeStatus::Failed, std::time::Duration::ZERO)
        }
    }
    fn ended(error: server::McpServerError, latency: std::time::Duration) -> Self {
        match error {
            server::McpServerError::AuthRequired { expired } => Self {
                expired: Some(expired),
                ..Self::base(ProbeStatus::AuthRequired, latency)
            },
            server::McpServerError::InsufficientScope(scopes) => Self {
                missing_scopes: Some(scopes.split_whitespace().map(str::to_owned).collect()),
                ..Self::base(ProbeStatus::AuthRequired, latency)
            },
            server::McpServerError::Timeout { .. } => {
                Self::failed(ProbeReason::Timeout, error, latency)
            }
            server::McpServerError::InvalidResponse(_) => {
                Self::failed(ProbeReason::Response, error, latency)
            }
            server::McpServerError::Cleanup => Self::failed(ProbeReason::Cleanup, error, latency),
            _ => Self::failed(ProbeReason::Unavailable, error, latency),
        }
    }
}

pub struct McpCatalog {
    pub user_revision: String,
    pub project_revision: Option<String>,
    pub servers: BTreeMap<String, McpServerEntry>,
    pub invalid: Vec<McpInvalidEntry>,
}

pub struct McpInvalidEntry {
    pub id: String,
    pub source: McpSource,
    pub error: McpEntryError,
}

pub enum McpChange {
    Put(McpServerSettings),
    Remove,
    SetEnabled(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConnectionRetirement {
    Withdrawn,
    TargetUnavailable(String),
    TargetChanged,
}

pub struct McpConnection {
    service: Arc<McpServer>,
    released: Option<tokio::sync::watch::Sender<()>>,
    retirement: Arc<Mutex<Option<ConnectionRetirement>>>,
    source: Option<McpSource>,
}
impl McpConnection {
    fn temporary(service: Arc<McpServer>) -> Self {
        Self {
            service,
            released: None,
            retirement: Default::default(),
            source: None,
        }
    }
    pub fn source(&self) -> Option<McpSource> {
        self.source
    }
    pub fn state(&self) -> server::McpServerState {
        self.service.state()
    }
    pub fn failure(&self) -> Option<String> {
        self.service.failure()
    }
    pub fn generation(&self) -> u64 {
        self.service.generation()
    }
    pub fn discovered(&self) -> Option<Vec<server::McpTool>> {
        self.service.discovered()
    }
    pub fn withdrawn(&self) -> bool {
        matches!(self.retirement(), Some(ConnectionRetirement::Withdrawn))
    }
    pub(super) fn retirement(&self) -> Option<ConnectionRetirement> {
        self.retirement.lock().unwrap().clone()
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<server::McpServerState> {
        self.service.subscribe()
    }
    pub fn tool_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.service.tool_changes()
    }
    pub fn credential_changes(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.service.credential_changes()
    }
    pub async fn tools(&self, cancel: &CancellationToken) -> server::Result<Vec<server::McpTool>> {
        self.service.tools(cancel).await
    }
    pub async fn call(
        &self,
        name: String,
        arguments: dim_agent_types::JsonObject,
        cancel: &CancellationToken,
    ) -> server::Result<dim_agent_types::ToolResult> {
        self.service.call(name, arguments, cancel).await
    }
    async fn call_with_origin(
        &self,
        name: String,
        arguments: dim_agent_types::JsonObject,
        origin: elicitation::CallOrigin,
        cancel: &CancellationToken,
    ) -> server::Result<dim_agent_types::ToolResult> {
        self.service
            .call_with_origin(name, arguments, origin, cancel)
            .await
    }
    pub async fn call_result(
        &self,
        name: String,
        arguments: dim_agent_types::JsonObject,
        cancel: &CancellationToken,
    ) -> std::result::Result<server::McpCall, server::ViewFailure> {
        self.service.call_result(name, arguments, cancel).await
    }
    pub async fn resource(
        &self,
        uri: String,
        cancel: &CancellationToken,
    ) -> std::result::Result<server::McpResource, server::ViewFailure> {
        self.service.resource(uri, cancel).await
    }
}
impl Drop for McpConnection {
    fn drop(&mut self) {
        if let Some(released) = &self.released {
            released.send_replace(());
        }
    }
}

fn resolved_entry(
    settings: &Settings,
    source: McpSource,
    id: &str,
    configuration: McpServerSettings,
    secret: Option<&McpSecretEntry>,
    enablement: &McpProjectEnablement,
    protected: &BTreeSet<String>,
) -> Result<McpResolvedEntry> {
    let origin = match source {
        McpSource::User => config::Origin::User,
        McpSource::Plugins => config::Origin::Plugin,
        McpSource::Project(_) => config::Origin::Workspace { overlay: secret },
    };
    let expansion = config::connected(
        settings,
        configuration.clone(),
        config::Connection {
            scope: source.scope(),
            id,
            secret,
            origin,
            enablement,
            environment: &daemon_environment,
            protected,
        },
    )?;
    let configuration = config::viewed(
        settings,
        source.scope(),
        id,
        configuration,
        secret,
        enablement,
    )?;
    let credential = auth::credential_key(id, &expansion.configuration).map(|(key, _)| key);
    Ok(McpResolvedEntry {
        entry: McpServerEntry {
            source,
            configuration,
            referenced_variables: expansion.referenced,
            unset_variables: expansion.unset,
            credential,
        },
        secret: secret.cloned(),
        expanded: expansion.configuration,
    })
}

pub type McpPluginRefusal = (String, Option<&'static str>);

pub struct McpService {
    settings: Arc<Settings>,
    credentials: Arc<CredentialVariables>,
    refused: Mutex<BTreeMap<String, McpPluginRefusal>>,
    publication: Arc<publication::Publication>,
    stopping: CancellationToken,
    gate: Mutex<()>,
    tasks: TaskTracker,
}
pub(crate) fn pending_elicitation_summary(
    session: &McpSession,
) -> dim_agent_types::PendingRequestSummary {
    session::elicitation(session).pending_summary()
}

pub(crate) fn pending_elicitation_by_branch(
    session: &McpSession,
) -> BTreeMap<String, dim_agent_types::PendingRequestSummary> {
    session::elicitation(session).pending_by_branch()
}

pub fn management_key() -> Key<McpOperations> {
    Key::named("dim/mcp/management")
}

#[derive(Clone)]
pub struct McpOperations(Arc<McpService>);
impl McpOperations {
    pub fn new(owner: Arc<McpService>) -> Self {
        Self(owner)
    }

    pub fn project_root(&self, cwd: &std::path::Path) -> Option<usize> {
        self.0
            .settings
            .authorized_projects()
            .into_iter()
            .find(|project| std::path::Path::new(&project.cwd) == cwd)
            .map(|project| project.root)
    }

    pub fn applied(&self) -> tokio::sync::watch::Receiver<BTreeMap<McpSource, McpApplication>> {
        self.0.publication.applied()
    }

    pub fn refresh(&self) {
        self.0.publication.refresh();
    }

    pub fn policy(&self) -> McpStdioPolicy {
        self.0.publication.policy()
    }

    pub async fn server(
        &self,
        instance_owner: McpOwner,
        project: Option<usize>,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<Arc<McpConnection>> {
        self.0
            .clone()
            .server(instance_owner, project, id, cancel)
            .await
    }

    pub async fn disconnect(
        &self,
        source: impl Into<McpSource>,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.0.clone().disconnect(source, id, cancel).await
    }

    pub fn application(&self, source: impl Into<McpSource>) -> McpApplication {
        self.0.application(source)
    }

    pub async fn catalog(
        &self,
        project: Option<usize>,
        cancel: &CancellationToken,
    ) -> Result<McpCatalog> {
        self.0.catalog(project, cancel).await
    }

    pub async fn entry(
        &self,
        source: McpSource,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<McpServerEntry> {
        self.0.entry(source, id, cancel).await
    }

    pub async fn editable(
        &self,
        source: McpSource,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<McpEditableEntry> {
        self.0.editable(source, id, cancel).await
    }

    pub async fn overlay(
        &self,
        source: SettingsScope,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<Option<McpSecretEntry>> {
        self.0.overlay(source, id, cancel).await
    }

    pub async fn clear_secret_if(
        &self,
        source: SettingsScope,
        id: String,
        generation: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.0.clear_secret_if(source, id, generation, cancel).await
    }

    pub async fn update(
        &self,
        source: SettingsScope,
        expected: String,
        id: String,
        change: McpChange,
        cancel: &CancellationToken,
    ) -> Result<String> {
        self.0.update(source, expected, id, change, cancel).await
    }

    pub async fn move_entry(
        &self,
        from: McpSource,
        to: McpSource,
        id: String,
        expected_from: String,
        expected_to: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.0
            .move_entry(from, to, id, expected_from, expected_to, cancel)
            .await
    }
}

#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum McpFaceError {
    #[error("{message}")]
    McpInvalidConfig {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'static str>,
    },
    #[error("{message}")]
    McpSettingsConflict { message: String },
    #[error("{message}")]
    McpSettingsRead { message: String },
    #[error("Server service is reloading; retry")]
    ServiceReloading,
    #[error("{message}")]
    OperationInterrupted { message: String },
    #[error("{message}")]
    McpLocalStdioDisabled { message: String },
    #[error("{message}")]
    McpTargetNotAllowed { message: String },
    #[error("{message}")]
    McpTargetOffline { message: String },
    #[error("{message}")]
    McpUnavailable { message: String },
}

impl McpFaceError {
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::McpInvalidConfig { reason, .. } => *reason,
            _ => None,
        }
    }
}

impl From<McpError> for McpFaceError {
    fn from(error: McpError) -> Self {
        match error {
            McpError::Settings(SettingsError::Conflict) => Self::McpSettingsConflict {
                message: SettingsError::Conflict.to_string(),
            },
            McpError::Settings(
                error @ (SettingsError::Invalid(_)
                | SettingsError::Document(_)
                | SettingsError::DocumentShape { .. }),
            ) => Self::McpInvalidConfig {
                message: error.to_string(),
                reason: error.reason(),
            },
            error @ (McpError::InvalidId | McpError::InvalidEntry(_)) => Self::McpInvalidConfig {
                message: error.to_string(),
                reason: None,
            },
            McpError::Closed
            | McpError::Settings(SettingsError::Closed)
            | McpError::Auth(McpAuthError::Closed) => Self::ServiceReloading,
            error @ (McpError::Cancelled | McpError::Settings(SettingsError::Cancelled)) => {
                Self::OperationInterrupted {
                    message: error.to_string(),
                }
            }
            McpError::Settings(SettingsError::Worker(_)) => Self::McpSettingsRead {
                message: "MCP worker failed".into(),
            },
            McpError::Settings(error) => Self::McpSettingsRead {
                message: error.to_string(),
            },
            McpError::Worker(_) => Self::McpUnavailable {
                message: "MCP worker failed".into(),
            },
            error @ McpError::Server(McpServerError::LocalStdioDisabled) => {
                Self::McpLocalStdioDisabled {
                    message: error.to_string(),
                }
            }
            error @ McpError::Server(McpServerError::TargetNotAllowed { .. }) => {
                Self::McpTargetNotAllowed {
                    message: error.to_string(),
                }
            }
            error @ McpError::Server(McpServerError::TargetOffline { .. }) => {
                Self::McpTargetOffline {
                    message: error.to_string(),
                }
            }
            error => Self::McpUnavailable {
                message: error.to_string(),
            },
        }
    }
}

fn validate_plugin_registration(
    plugin: &str,
    dir: &str,
    document: serde_json::Value,
) -> crate::settings::Result<McpPluginDocument> {
    let dir = std::path::PathBuf::from(dir);
    McpSettings::from_value(document).and_then(|mut document| {
        if let Some(error) = document.invalid_entries().values().next() {
            return Err(SettingsError::Document(error.to_string()));
        }
        if plugin.contains(':') || document.entries().keys().any(|id| id.contains(':')) {
            return Err(SettingsError::Invalid(
                "MCP plugin and server names must not contain ':'",
            ));
        }
        document.extra.clear();
        let registration = McpPluginDocument {
            dir,
            servers: document,
        };
        McpPluginServers {
            plugins: BTreeMap::from([(plugin.to_owned(), registration.clone())]),
            extra: BTreeMap::new(),
        }
        .validate()
        .and_then(|()| registration.confine())
        .map(|()| registration)
    })
}

#[rutis::service]
impl McpService {
    pub async fn register(
        &self,
        request: RegisterMcpPlugin,
    ) -> std::result::Result<(), McpFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        let RegisterMcpPlugin {
            plugin,
            dir,
            document,
        } = request;
        let valid = validate_plugin_registration(&plugin, &dir, document);
        let result = match valid {
            Ok(registration) => {
                self.set_plugin(plugin.clone(), Some(registration), &cancel)
                    .await
            }
            Err(error) => {
                let _ = self.set_plugin(plugin.clone(), None, &cancel).await;
                Err(error.into())
            }
        };
        let mut refused = self.refused.lock().unwrap();
        match &result {
            Err(McpError::Settings(error)) => {
                refused.insert(plugin, (error.to_string(), error.reason()));
            }
            Err(error) => {
                refused.insert(plugin, (error.to_string(), None));
            }
            Ok(()) => {
                refused.remove(&plugin);
            }
        };
        Ok(result?)
    }

    pub async fn withdraw(
        &self,
        request: McpPluginRequest,
    ) -> std::result::Result<(), McpFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        self.set_plugin(request.plugin.clone(), None, &cancel)
            .await?;
        self.refused.lock().unwrap().remove(&request.plugin);
        Ok(())
    }

    pub async fn register_runtime(
        &self,
        caller: &Ctx,
        request: RegisterMcpPlugin,
    ) -> std::result::Result<(), McpFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        let RegisterMcpPlugin {
            plugin,
            dir,
            document,
        } = request;
        let name = plugin.strip_prefix("compat:").unwrap_or(&plugin);
        let registration =
            validate_plugin_registration(name, &dir, document).map_err(McpError::from)?;
        let changed = self
            .publication
            .register_runtime(caller, plugin, registration)?;
        if changed {
            let publication = self.publication.clone();
            let _ = self
                .run(&cancel, move |_, cancel| async move {
                    publication.settle(&cancel).await
                })
                .await;
        }
        Ok(())
    }

    pub async fn withdraw_runtime(
        &self,
        caller: &Ctx,
        request: McpPluginRequest,
    ) -> std::result::Result<(), McpFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        if self.publication.withdraw_runtime(caller, &request.plugin) {
            let publication = self.publication.clone();
            let _ = self
                .run(&cancel, move |_, cancel| async move {
                    publication.settle(&cancel).await
                })
                .await;
        }
        Ok(())
    }

    pub async fn plugins(&self) -> std::result::Result<Vec<String>, McpFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        Ok(self
            .run(&cancel, move |settings, cancel| async move {
                Ok(config::read_doc::<McpPluginServers>(
                    &settings,
                    McpPluginServers::NAMESPACE,
                    SettingsScope::User,
                    &cancel,
                )
                .await?
                .document
                .plugins
                .into_keys()
                .collect())
            })
            .await?)
    }

    pub fn refusal(&self, request: McpPluginRequest) -> Option<McpPluginRefusal> {
        self.refused.lock().unwrap().get(&request.plugin).cloned()
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterMcpPlugin {
    pub plugin: String,
    pub dir: String,
    pub document: serde_json::Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpPluginRequest {
    pub plugin: String,
}

impl McpService {
    pub(in crate::mcp) fn protected(&self) -> BTreeSet<String> {
        self.credentials.variables().variables
    }

    pub(in crate::mcp) async fn server(
        self: &Arc<Self>,
        instance_owner: McpOwner,
        project: Option<usize>,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<Arc<McpConnection>> {
        let owner = self.clone();
        self.run(cancel, move |_, cancel| async move {
            owner
                .publication
                .acquire(instance_owner, project, id, &cancel)
                .await
        })
        .await
    }

    pub(in crate::mcp) async fn disconnect(
        self: &Arc<Self>,
        source: impl Into<McpSource>,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let source = source.into();
        let owner = self.clone();
        self.run(cancel, move |_, cancel| async move {
            owner.publication.disconnect(source, id, &cancel).await
        })
        .await
    }

    pub(in crate::mcp) fn application(&self, source: impl Into<McpSource>) -> McpApplication {
        self.publication.application(source.into())
    }

    async fn set_plugin(
        &self,
        plugin: String,
        registration: Option<McpPluginDocument>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let changed = self
            .run(cancel, move |settings, cancel| async move {
                loop {
                    let current = config::read_doc::<McpPluginServers>(
                        &settings,
                        McpPluginServers::NAMESPACE,
                        SettingsScope::User,
                        &cancel,
                    )
                    .await?;
                    let mut document = current.document;
                    if document.plugins.get(&plugin) == registration.as_ref() {
                        return Ok(false);
                    }
                    match &registration {
                        Some(registration) => {
                            document
                                .plugins
                                .insert(plugin.clone(), registration.clone());
                        }
                        None => {
                            document.plugins.remove(&plugin);
                        }
                    }
                    match config::replace_doc(
                        &settings,
                        McpPluginServers::NAMESPACE,
                        SettingsScope::User,
                        &current.revision,
                        document,
                        &cancel,
                    )
                    .await
                    {
                        Ok(_) => return Ok(true),
                        Err(SettingsError::Conflict) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
            })
            .await?;
        if changed {
            let publication = self.publication.clone();
            let _ = self
                .run(cancel, move |_, cancel| async move {
                    publication.settle(&cancel).await
                })
                .await;
        }
        Ok(())
    }

    pub(in crate::mcp) async fn catalog(
        &self,
        project: Option<usize>,
        cancel: &CancellationToken,
    ) -> Result<McpCatalog> {
        self.publication.refresh();
        let credentials = self.credentials.clone();
        let publication = self.publication.clone();
        self.run(cancel, move |settings, cancel| async move {
            let protected = credentials.variables().variables;
            let mut catalog = McpCatalog {
                user_revision: String::new(),
                project_revision: None,
                servers: BTreeMap::new(),
                invalid: Vec::new(),
            };
            let mut invalid: BTreeMap<(McpSource, String), McpEntryError> = BTreeMap::new();
            let enablement = match project {
                Some(_) => config::read_doc::<McpProjectEnablement>(
                    &settings,
                    McpProjectEnablement::NAMESPACE,
                    SettingsScope::User,
                    &cancel,
                )
                .await
                .map(|snapshot| snapshot.document)
                .unwrap_or_default(),
                None => McpProjectEnablement::default(),
            };
            let secrets = match project {
                Some(_) => {
                    config::read_doc::<McpSecrets>(
                        &settings,
                        McpSecrets::NAMESPACE,
                        SettingsScope::User,
                        &cancel,
                    )
                    .await?
                    .document
                }
                None => McpSecrets::default(),
            };
            for source in sources_in_precedence(project) {
                let Some(scope) = source.scope() else {
                    let mut plugins = config::read_doc::<McpPluginServers>(
                        &settings,
                        McpPluginServers::NAMESPACE,
                        SettingsScope::User,
                        &cancel,
                    )
                    .await?;
                    publication.merge_runtime_plugins(&mut plugins.document);
                    let (entries, broken) = plugins.document.into_entries();
                    for (id, error) in broken {
                        invalid.insert((source, id), error);
                    }
                    for (id, configuration) in entries {
                        let entry = resolved_entry(
                            &settings,
                            source,
                            &id,
                            configuration,
                            None,
                            &enablement,
                            &protected,
                        )?
                        .entry;
                        catalog.servers.insert(id, entry);
                    }
                    continue;
                };
                let workspace = match scope {
                    SettingsScope::Project(_) => Some(config::workspace(&settings, scope)?),
                    SettingsScope::User => None,
                };
                let snapshot = config::read_doc::<McpSettings>(
                    &settings,
                    McpSettings::NAMESPACE,
                    scope,
                    &cancel,
                )
                .await?;
                match scope {
                    SettingsScope::User => catalog.user_revision = snapshot.revision,
                    SettingsScope::Project(_) => {
                        let overlays = workspace
                            .as_ref()
                            .map_or_else(BTreeMap::new, |workspace| secrets.overlays(workspace));
                        catalog.project_revision =
                            Some(source_revision(scope, &snapshot.revision, &overlays));
                    }
                }
                let document = snapshot.document;
                let (servers, invalid_entries) = document.into_parts();
                for (id, configuration) in servers {
                    let secret = workspace
                        .as_ref()
                        .and_then(|workspace| secrets.get(workspace, &id));
                    let entry = resolved_entry(
                        &settings,
                        source,
                        &id,
                        configuration,
                        secret,
                        &enablement,
                        &protected,
                    )?
                    .entry;
                    catalog.servers.insert(id, entry);
                }
                for (id, error) in invalid_entries {
                    invalid.insert((source, id.clone()), error);
                }
            }
            catalog.invalid = invalid
                .into_iter()
                .map(|((source, id), error)| McpInvalidEntry { id, source, error })
                .collect();
            Ok(catalog)
        })
        .await
    }

    pub(in crate::mcp) async fn entry(
        &self,
        source: McpSource,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<McpServerEntry> {
        Ok(self.resolved(source, id, cancel).await?.entry)
    }

    pub(in crate::mcp) async fn resolved(
        &self,
        source: McpSource,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<McpResolvedEntry> {
        let credentials = self.credentials.clone();
        let publication = self.publication.clone();
        self.run(cancel, move |settings, cancel| async move {
            let protected = credentials.variables().variables;
            let Some(scope) = source.scope() else {
                let mut plugins = config::read_doc::<McpPluginServers>(
                    &settings,
                    McpPluginServers::NAMESPACE,
                    SettingsScope::User,
                    &cancel,
                )
                .await?;
                publication.merge_runtime_plugins(&mut plugins.document);
                let (mut entries, mut invalid) = plugins.document.into_entries();
                let Some(configuration) = entries.remove(&id) else {
                    return match invalid.remove(&id) {
                        Some(error) => Err(McpError::InvalidEntry(error)),
                        None => Err(McpError::UnknownServer),
                    };
                };
                return resolved_entry(
                    &settings,
                    source,
                    &id,
                    configuration,
                    None,
                    &McpProjectEnablement::default(),
                    &protected,
                );
            };
            let source = scope;
            let snapshot =
                config::read_doc::<McpSettings>(&settings, McpSettings::NAMESPACE, source, &cancel)
                    .await?;
            let document = snapshot.document;
            let Some(configuration) = document.get(&id).cloned() else {
                return match document.invalid_error(&id) {
                    Some(error) => Err(McpError::InvalidEntry(error.clone())),
                    None => Err(McpError::UnknownServer),
                };
            };
            let secret = secret(&settings, source, &id, &cancel).await?;
            let enablement = enablement(&settings, source, &cancel).await;
            resolved_entry(
                &settings,
                source.into(),
                &id,
                configuration,
                secret.as_ref(),
                &enablement,
                &protected,
            )
        })
        .await
    }

    pub(in crate::mcp) async fn editable(
        &self,
        source: McpSource,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<McpEditableEntry> {
        if id.trim().is_empty() {
            return Err(McpError::InvalidId);
        }
        let protected = self.protected();
        let publication = self.publication.clone();
        self.run(cancel, move |settings, cancel| async move {
            let Some(scope) = source.scope() else {
                let mut plugins = config::read_doc::<McpPluginServers>(
                    &settings,
                    McpPluginServers::NAMESPACE,
                    SettingsScope::User,
                    &cancel,
                )
                .await?;
                publication.merge_runtime_plugins(&mut plugins.document);
                let configuration = match plugins.document.declared(&id) {
                    Ok(Some(configuration)) => configuration,
                    Ok(None) => return Err(McpError::UnknownServer),
                    Err(error) => return Err(McpError::InvalidEntry(error)),
                };
                let expansion = config::connected(
                    &settings,
                    configuration.clone(),
                    config::Connection {
                        scope: None,
                        id: &id,
                        secret: None,
                        origin: config::Origin::Plugin,
                        enablement: &McpProjectEnablement::default(),
                        environment: &daemon_environment,
                        protected: &protected,
                    },
                )?;
                return Ok(McpEditableEntry {
                    enabled: configuration.enabled(),
                    configuration,
                    referenced_variables: expansion.referenced,
                    unset_variables: expansion.unset,
                    revision: None,
                    secrets_in_user_scope: false,
                    secret: None,
                });
            };
            let snapshot =
                config::read_doc::<McpSettings>(&settings, McpSettings::NAMESPACE, scope, &cancel)
                    .await?;
            let Some(mut configuration) = snapshot.document.get(&id).cloned() else {
                return match snapshot.document.invalid_error(&id) {
                    Some(error) => Err(McpError::InvalidEntry(error.clone())),
                    None => Err(McpError::UnknownServer),
                };
            };
            let overlays = overlays(&settings, scope, &cancel).await?;
            let secret = overlays.get(&id).cloned();
            if let Some(secret) = &secret {
                config::merge_secret(&mut configuration, secret)?;
            }
            let origin = match scope {
                SettingsScope::User => config::Origin::User,
                SettingsScope::Project(_) => config::Origin::Workspace {
                    overlay: secret.as_ref(),
                },
            };
            let expansion = config::connected(
                &settings,
                configuration.clone(),
                config::Connection {
                    scope: None,
                    id: &id,
                    secret: None,
                    origin,
                    enablement: &McpProjectEnablement::default(),
                    environment: &daemon_environment,
                    protected: &protected,
                },
            )?;
            let enabled = match scope {
                SettingsScope::User => configuration.enabled(),
                SettingsScope::Project(_) => {
                    let enablement = enablement(&settings, scope, &cancel).await;
                    let workspace = config::workspace(&settings, scope)?;
                    enablement.contains(&workspace, &id)
                }
            };
            Ok(McpEditableEntry {
                configuration,
                referenced_variables: expansion.referenced,
                unset_variables: expansion.unset,
                revision: Some(source_revision(scope, &snapshot.revision, &overlays)),
                enabled,
                secrets_in_user_scope: secret.is_some(),
                secret,
            })
        })
        .await
    }

    pub(in crate::mcp) async fn overlay(
        &self,
        source: SettingsScope,
        id: String,
        cancel: &CancellationToken,
    ) -> Result<Option<McpSecretEntry>> {
        if id.trim().is_empty() {
            return Err(McpError::InvalidId);
        }
        self.run(cancel, move |settings, cancel| async move {
            secret(&settings, source, &id, &cancel).await
        })
        .await
    }

    pub(in crate::mcp) async fn clear_secret_if(
        &self,
        source: SettingsScope,
        id: String,
        generation: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if id.trim().is_empty() {
            return Err(McpError::InvalidId);
        }
        self.run(cancel, move |settings, cancel| async move {
            let workspace = config::workspace(&settings, source)?;
            remove_secret_if(&settings, &workspace, &id, &generation, &cancel).await
        })
        .await
    }

    pub(in crate::mcp) async fn connected(
        &self,
        scope: SettingsScope,
        id: String,
        configuration: McpServerSettings,
        overlay: Option<McpSecretEntry>,
        cancel: &CancellationToken,
    ) -> Result<config::Expanded> {
        let protected = self.protected();
        self.run(cancel, move |settings, cancel| async move {
            let enablement = enablement(&settings, scope, &cancel).await;
            let origin = match scope {
                SettingsScope::User => config::Origin::User,
                SettingsScope::Project(_) => config::Origin::Workspace {
                    overlay: overlay.as_ref(),
                },
            };
            Ok(config::connected(
                &settings,
                configuration,
                config::Connection {
                    scope: Some(scope),
                    id: &id,
                    secret: None,
                    origin,
                    enablement: &enablement,
                    environment: &daemon_environment,
                    protected: &protected,
                },
            )?)
        })
        .await
    }

    pub(in crate::mcp) async fn test(
        &self,
        ctx: Ctx,
        id: String,
        configuration: McpServerSettings,
        cancel: &CancellationToken,
    ) -> Result<McpProbe> {
        if let McpServerSettings::Remote { url, .. } = &configuration {
            let unresolved = config::unresolved(url);
            if !unresolved.is_empty() {
                return Ok(McpProbe::unresolved(&unresolved));
            }
        }
        let policy = self.publication.policy();
        if let Some(target) = configuration.stdio_target() {
            server::resolve_stdio_target(&ctx, policy, None, target)?;
        }
        self.run(cancel, move |_, cancel| async move {
            let key = Key::<McpServer>::dynamic(format!("mcp-test:{}", uuid::Uuid::new_v4()))
                .instance(ctx.instance());
            let plugin =
                server::McpServerPlugin::new(&id, configuration, key.clone())?.with_policy(policy);
            let started = std::time::Instant::now();
            let view = ctx.plugin(plugin);
            let operation = async {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(McpError::Cancelled),
                    loaded = &view => loaded.map_err(|_| McpError::Unavailable)?,
                }
                let service = ctx.get_at(&key).ok_or(McpError::Unavailable)?;
                service.tools(&cancel).await.map_err(McpError::from)
            };
            let outcome = tokio::time::timeout(PROBE_DEADLINE, operation).await;
            let latency = started.elapsed();
            let probe = match outcome {
                Ok(Ok(tools)) => Ok(McpProbe::connected(tools, latency)),
                Ok(Err(
                    error @ McpError::Server(
                        server::McpServerError::LocalStdioDisabled
                        | server::McpServerError::TargetNotAllowed { .. }
                        | server::McpServerError::TargetOffline { .. },
                    ),
                )) => Err(error),
                Ok(Err(McpError::Server(error))) => Ok(McpProbe::ended(error, latency)),
                Ok(Err(error)) => Err(error),
                Err(_deadline) => Ok(McpProbe::failed(
                    ProbeReason::Timeout,
                    server::McpServerError::Timeout {
                        millis: PROBE_DEADLINE.as_millis() as u64,
                        origin: "the probe deadline",
                    },
                    latency,
                )),
            };
            if view.shutdown().await.is_err() || view.state().error.is_some() {
                return Ok(McpProbe::failed(
                    ProbeReason::Cleanup,
                    server::McpServerError::Cleanup,
                    latency,
                ));
            }
            probe
        })
        .await
    }

    pub(in crate::mcp) async fn update(
        &self,
        source: SettingsScope,
        expected: String,
        id: String,
        change: McpChange,
        cancel: &CancellationToken,
    ) -> Result<String> {
        if id.trim().is_empty() {
            return Err(McpError::InvalidId);
        }
        let withdraws = matches!(change, McpChange::SetEnabled(false) | McpChange::Remove);
        let publication = self.publication.clone();
        let cleanup_id = id.clone();
        let supplied = expected.clone();
        let written = self
            .run(cancel, move |settings, cancel| async move {
                write(&settings, source, expected, id, change, &cancel).await
            })
            .await?;
        if let Some(captured) = written.captured {
            self.clear_secret_if(source, cleanup_id, captured, cancel)
                .await?;
        }
        if written.entry_absent {
            return Err(McpError::UnknownServer);
        }
        if withdraws {
            let _ = self
                .run(cancel, move |_, cancel| async move {
                    publication.settle(&cancel).await
                })
                .await;
        }
        let revision = match &written.revision {
            Some(document) => read_source_revision(&self.settings, source, document, cancel).await,
            None => supplied,
        };
        Ok(revision)
    }

    pub(in crate::mcp) async fn preview_import(
        &self,
        source: SettingsScope,
        document: McpSettings,
        cancel: &CancellationToken,
    ) -> Result<import::ImportPreview> {
        self.run(cancel, move |settings, cancel| async move {
            let snapshot =
                config::read_doc::<McpSettings>(&settings, McpSettings::NAMESPACE, source, &cancel)
                    .await?;
            let overlays = overlays(&settings, source, &cancel).await?;
            Ok(import::preview(
                &document,
                &snapshot.document,
                matches!(source, SettingsScope::Project(_)),
                &overlays,
                &source_revision(source, &snapshot.revision, &overlays),
            ))
        })
        .await
    }

    pub(in crate::mcp) async fn import_entries(
        &self,
        source: SettingsScope,
        expected: String,
        document: McpSettings,
        resolutions: BTreeMap<String, import::ImportResolution>,
        cancel: &CancellationToken,
    ) -> Result<String> {
        self.run(cancel, move |settings, cancel| async move {
            write_import(&settings, source, expected, document, resolutions, &cancel).await
        })
        .await
    }

    pub(in crate::mcp) async fn move_entry(
        &self,
        from: McpSource,
        to: McpSource,
        id: String,
        expected_from: String,
        expected_to: String,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if id.trim().is_empty() {
            return Err(McpError::InvalidId);
        }
        let from_scope = from.scope().ok_or_else(|| {
            McpError::Settings(SettingsError::Invalid("plugin entries are not movable"))
        })?;
        let to_scope = to.scope().ok_or_else(|| {
            McpError::Settings(SettingsError::Invalid("plugin entries are not movable"))
        })?;
        if from_scope == to_scope {
            return Err(McpError::Settings(SettingsError::Invalid(
                "source and destination must differ",
            )));
        }
        let into_project = matches!(to_scope, SettingsScope::Project(_));
        self.run(cancel, move |settings, cancel| async move {
            let from_snapshot = config::read_doc::<McpSettings>(
                &settings,
                McpSettings::NAMESPACE,
                from_scope,
                &cancel,
            )
            .await?;
            let to_snapshot = config::read_doc::<McpSettings>(
                &settings,
                McpSettings::NAMESPACE,
                to_scope,
                &cancel,
            )
            .await?;
            let from_overlays = overlays(&settings, from_scope, &cancel).await?;
            let to_overlays = overlays(&settings, to_scope, &cancel).await?;
            if source_revision(from_scope, &from_snapshot.revision, &from_overlays) != expected_from
                || source_revision(to_scope, &to_snapshot.revision, &to_overlays) != expected_to
            {
                return Err(SettingsError::Conflict.into());
            }
            if to_snapshot.document.contains(&id)
                || to_snapshot.document.invalid_error(&id).is_some()
            {
                return Err(McpError::MoveConflict);
            }
            let Some(mut entry) = from_snapshot.document.get(&id).cloned() else {
                return match from_snapshot.document.invalid_error(&id) {
                    Some(error) => Err(McpError::InvalidEntry(error.clone())),
                    None => Err(McpError::UnknownServer),
                };
            };
            let from_secret = from_overlays.get(&id);
            if let Some(secret) = from_secret {
                config::merge_secret(&mut entry, secret)?;
            }
            let enablement = enablement(&settings, from_scope, &cancel).await;
            let mut entry = config::effective(&settings, from_scope, &id, entry, &enablement)?;
            let mut document = McpSettings::default();
            document.insert(id.clone(), entry.clone());
            document.validate()?;

            match to_scope {
                SettingsScope::Project(_) => {
                    let workspace = config::workspace(&settings, to_scope)?;
                    let (skeleton, to_secret) = config::split_entry(&entry);
                    set_project_enabled(&settings, to_scope, &id, false, &cancel).await?;
                    let mut destination = to_snapshot.document;
                    destination.insert(id.clone(), skeleton);
                    config::replace_doc(
                        &settings,
                        McpSettings::NAMESPACE,
                        to_scope,
                        &to_snapshot.revision,
                        destination,
                        &cancel,
                    )
                    .await?;
                    if let Some(secret) = to_secret {
                        if let Err(error) =
                            write_secret(&settings, &workspace, &id, secret, &cancel).await
                        {
                            return Err(partial(error, into_project));
                        }
                    } else if let Err(error) =
                        remove_secret(&settings, &workspace, &id, &cancel).await
                    {
                        return Err(partial(error, into_project));
                    }
                    let mut source = from_snapshot.document;
                    source.remove(&id);
                    config::replace_doc(
                        &settings,
                        McpSettings::NAMESPACE,
                        from_scope,
                        &from_snapshot.revision,
                        source,
                        &cancel,
                    )
                    .await
                    .map_err(|error| partial(error.into(), into_project))?;
                }
                SettingsScope::User => {
                    let workspace = config::workspace(&settings, from_scope)?;
                    let enabled = enablement.contains(&workspace, &id);
                    let (McpServerSettings::Stdio { enabled: field, .. }
                    | McpServerSettings::Remote { enabled: field, .. }) = &mut entry;
                    *field = Some(enabled);
                    let mut destination = to_snapshot.document;
                    destination.insert(id.clone(), entry);
                    config::replace_doc(
                        &settings,
                        McpSettings::NAMESPACE,
                        to_scope,
                        &to_snapshot.revision,
                        destination,
                        &cancel,
                    )
                    .await?;
                    if let Err(error) =
                        set_project_enabled(&settings, from_scope, &id, false, &cancel).await
                    {
                        return Err(partial(error, into_project));
                    }
                    if from_secret.is_some()
                        && let Err(error) = remove_secret(&settings, &workspace, &id, &cancel).await
                    {
                        return Err(partial(error, into_project));
                    }
                    let mut source = from_snapshot.document;
                    source.remove(&id);
                    config::replace_doc(
                        &settings,
                        McpSettings::NAMESPACE,
                        from_scope,
                        &from_snapshot.revision,
                        source,
                        &cancel,
                    )
                    .await
                    .map_err(|error| partial(error.into(), into_project))?;
                }
            }
            Ok(())
        })
        .await
    }

    async fn run<T, F, Fut>(&self, cancel: &CancellationToken, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Settings>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let task = {
            let _guard = self.gate.lock().unwrap();
            if self.stopping.is_cancelled() {
                return Err(McpError::Closed);
            }
            if cancel.is_cancelled() {
                return Err(McpError::Cancelled);
            }
            let stopping = self.stopping.clone();
            let cancel = cancel.child_token();
            let settings = self.settings.clone();
            self.tasks.spawn(async move {
                let operation = operation(settings, cancel.clone());
                tokio::pin!(operation);
                tokio::select! {
                    biased;
                    _ = stopping.cancelled() => {},
                    result = &mut operation => return result,
                }
                cancel.cancel();
                operation.await
            })
        };
        task.await?
    }
}

async fn enablement(
    settings: &Settings,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> McpProjectEnablement {
    match scope {
        SettingsScope::User => McpProjectEnablement::default(),
        SettingsScope::Project(_) => config::read_doc::<McpProjectEnablement>(
            settings,
            McpProjectEnablement::NAMESPACE,
            SettingsScope::User,
            cancel,
        )
        .await
        .map(|snapshot| snapshot.document)
        .unwrap_or_default(),
    }
}

async fn secret(
    settings: &Settings,
    scope: SettingsScope,
    id: &str,
    cancel: &CancellationToken,
) -> Result<Option<McpSecretEntry>> {
    let SettingsScope::Project(_) = scope else {
        return Ok(None);
    };
    let workspace = config::workspace(settings, scope)?;
    let snapshot = config::read_doc::<McpSecrets>(
        settings,
        McpSecrets::NAMESPACE,
        SettingsScope::User,
        cancel,
    )
    .await?;
    Ok(snapshot.document.get(&workspace, id).cloned())
}

const PROBE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

struct WriteOutcome {
    revision: Option<String>,
    captured: Option<String>,
    entry_absent: bool,
}

async fn write(
    settings: &Arc<Settings>,
    source: SettingsScope,
    expected: String,
    id: String,
    change: McpChange,
    cancel: &CancellationToken,
) -> Result<WriteOutcome> {
    let project = matches!(source, SettingsScope::Project(_));
    if project && matches!(change, McpChange::SetEnabled(false)) {
        let snapshot =
            config::read_doc::<McpSettings>(settings, McpSettings::NAMESPACE, source, cancel).await;
        if let Ok(snapshot) = &snapshot
            && let Some(error) = snapshot.document.invalid_error(&id)
        {
            return Err(McpError::InvalidEntry(error.clone()));
        }
        set_project_enabled(settings, source, &id, false, cancel).await?;
        return Ok(WriteOutcome {
            revision: snapshot.map(|snapshot| snapshot.revision).ok(),
            captured: None,
            entry_absent: false,
        });
    }
    let snapshot =
        config::read_doc::<McpSettings>(settings, McpSettings::NAMESPACE, source, cancel).await?;
    let overlays = overlays(settings, source, cancel).await?;
    if source_revision(source, &snapshot.revision, &overlays) != expected {
        return Err(SettingsError::Conflict.into());
    }
    let mut document = snapshot.document;
    if project && matches!(change, McpChange::SetEnabled(true)) {
        if let Some(error) = document.invalid_error(&id) {
            return Err(McpError::InvalidEntry(error.clone()));
        }
        if !document.contains(&id) {
            return Err(McpError::UnknownServer);
        }
        set_project_enabled(settings, source, &id, true, cancel).await?;
        return Ok(WriteOutcome {
            revision: Some(snapshot.revision),
            captured: None,
            entry_absent: false,
        });
    }
    let removed = match change {
        McpChange::Put(configuration) => {
            let configuration = configuration
                .canonical(&id)
                .map_err(McpError::InvalidEntry)?;
            document.insert(id.clone(), configuration);
            None
        }
        McpChange::Remove => {
            let present = document.contains(&id) || document.invalid_error(&id).is_some();
            document.remove(&id);
            if project && present {
                set_project_enabled(settings, source, &id, false, cancel).await?;
            }
            Some(present)
        }
        McpChange::SetEnabled(value) => {
            let Some(configuration) = document.configure_mut(&id) else {
                return match document.invalid_error(&id) {
                    Some(error) => Err(McpError::InvalidEntry(error.clone())),
                    None => Err(McpError::UnknownServer),
                };
            };
            let (McpServerSettings::Stdio { enabled, .. }
            | McpServerSettings::Remote { enabled, .. }) = configuration;
            *enabled = Some(value);
            None
        }
    };
    let Some(present) = removed else {
        let written = config::replace_doc(
            settings,
            McpSettings::NAMESPACE,
            source,
            &snapshot.revision,
            document,
            cancel,
        )
        .await?;
        return Ok(WriteOutcome {
            revision: Some(written.revision),
            captured: None,
            entry_absent: false,
        });
    };
    let captured = overlays.get(&id).map(|secret| secret.generation.clone());
    let revision = if present {
        config::replace_doc(
            settings,
            McpSettings::NAMESPACE,
            source,
            &snapshot.revision,
            document,
            cancel,
        )
        .await?
        .revision
    } else {
        snapshot.revision.clone()
    };
    Ok(WriteOutcome {
        revision: Some(revision),
        captured,
        entry_absent: !present,
    })
}

async fn write_import(
    settings: &Arc<Settings>,
    source: SettingsScope,
    expected: String,
    document: McpSettings,
    resolutions: BTreeMap<String, import::ImportResolution>,
    cancel: &CancellationToken,
) -> Result<String> {
    let snapshot =
        config::read_doc::<McpSettings>(settings, McpSettings::NAMESPACE, source, cancel).await?;
    let project = matches!(source, SettingsScope::Project(_));
    let overlays = overlays(settings, source, cancel).await?;
    if source_revision(source, &snapshot.revision, &overlays) != expected {
        return Err(SettingsError::Conflict.into());
    }
    let changes = import::plan(
        &document,
        &snapshot.document,
        project,
        &overlays,
        &resolutions,
    )?;
    if changes.is_empty() {
        return Ok(source_revision(source, &snapshot.revision, &overlays));
    }
    let mut target = snapshot.document;
    if !project {
        for (id, configuration) in changes {
            target.insert(id, configuration);
        }
        let written = config::replace_doc(
            settings,
            McpSettings::NAMESPACE,
            source,
            &snapshot.revision,
            target,
            cancel,
        )
        .await?;
        return Ok(source_revision(source, &written.revision, &overlays));
    }
    let workspace = config::workspace(settings, source)?;
    for id in changes.keys() {
        set_project_enabled(settings, source, id, false, cancel).await?;
    }
    let mut records = Vec::with_capacity(changes.len());
    for (id, configuration) in changes {
        let (skeleton, record) = config::split_entry(&configuration);
        target.insert(id.clone(), skeleton);
        records.push((id, record));
    }
    let revision = config::replace_doc(
        settings,
        McpSettings::NAMESPACE,
        source,
        &snapshot.revision,
        target,
        cancel,
    )
    .await?
    .revision;
    #[cfg(feature = "testing")]
    import::testing::pause(&workspace).await;
    write_import_secrets(settings, &workspace, &records, &overlays, cancel)
        .await
        .map_err(|_| McpError::ImportPartial)?;
    Ok(read_source_revision(settings, source, &revision, cancel).await)
}

async fn write_import_secrets(
    settings: &Arc<Settings>,
    workspace: &str,
    records: &[(String, Option<McpSecretEntry>)],
    planned: &BTreeMap<String, McpSecretEntry>,
    cancel: &CancellationToken,
) -> Result<()> {
    loop {
        let snapshot = config::read_doc::<McpSecrets>(
            settings,
            McpSecrets::NAMESPACE,
            SettingsScope::User,
            cancel,
        )
        .await?;
        let current = snapshot
            .document
            .entries
            .get(workspace)
            .cloned()
            .unwrap_or_default();
        if records.iter().any(|(id, _)| {
            current.get(id).map(|record| &record.generation)
                != planned.get(id).map(|record| &record.generation)
        }) {
            return Err(SettingsError::Conflict.into());
        }
        let mut document = snapshot.document;
        for (id, record) in records {
            match record {
                Some(record) => {
                    let mut record = record.clone();
                    record.generation = uuid::Uuid::new_v4().to_string();
                    document.set(workspace, id, record);
                }
                None => {
                    document.remove(workspace, id);
                }
            }
        }
        match config::replace_doc(
            settings,
            McpSecrets::NAMESPACE,
            SettingsScope::User,
            &snapshot.revision,
            document,
            cancel,
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(SettingsError::Conflict) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

async fn overlays(
    settings: &Arc<Settings>,
    source: SettingsScope,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, McpSecretEntry>> {
    let SettingsScope::Project(_) = source else {
        return Ok(BTreeMap::new());
    };
    let workspace = config::workspace(settings, source)?;
    Ok(
        config::read_doc::<McpSecrets>(
            settings,
            McpSecrets::NAMESPACE,
            SettingsScope::User,
            cancel,
        )
        .await?
        .document
        .overlays(&workspace),
    )
}

fn partial(_error: McpError, into_project: bool) -> McpError {
    McpError::MovePartial { into_project }
}

const PROJECT_REVISION_TAG: &[u8] = b"dim-mcp-project-source-v1";

fn project_revision(file: &str, overlays: &BTreeMap<String, McpSecretEntry>) -> String {
    let mut digest = Sha256::new();
    digest.update(PROJECT_REVISION_TAG);
    digest.update([0]);
    digest.update(file.as_bytes());
    for (id, record) in overlays {
        digest.update([0]);
        digest.update(id.as_bytes());
        digest.update([0]);
        digest.update(record.generation.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn source_revision(
    source: SettingsScope,
    file: &str,
    overlays: &BTreeMap<String, McpSecretEntry>,
) -> String {
    match source {
        SettingsScope::User => file.to_owned(),
        SettingsScope::Project(_) => project_revision(file, overlays),
    }
}

async fn read_source_revision(
    settings: &Arc<Settings>,
    source: SettingsScope,
    file: &str,
    cancel: &CancellationToken,
) -> String {
    match overlays(settings, source, cancel).await {
        Ok(overlays) => source_revision(source, file, &overlays),
        Err(_) => file.to_owned(),
    }
}

async fn write_secret(
    settings: &Arc<Settings>,
    workspace: &str,
    id: &str,
    mut secret: McpSecretEntry,
    cancel: &CancellationToken,
) -> Result<()> {
    secret.generation = uuid::Uuid::new_v4().to_string();
    let snapshot = config::read_doc::<McpSecrets>(
        settings,
        McpSecrets::NAMESPACE,
        SettingsScope::User,
        cancel,
    )
    .await?;
    let mut document = snapshot.document;
    document.set(workspace, id, secret);
    config::replace_doc(
        settings,
        McpSecrets::NAMESPACE,
        SettingsScope::User,
        &snapshot.revision,
        document,
        cancel,
    )
    .await?;
    Ok(())
}

async fn remove_secret(
    settings: &Arc<Settings>,
    workspace: &str,
    id: &str,
    cancel: &CancellationToken,
) -> Result<()> {
    let snapshot = config::read_doc::<McpSecrets>(
        settings,
        McpSecrets::NAMESPACE,
        SettingsScope::User,
        cancel,
    )
    .await?;
    let mut document = snapshot.document;
    if !document.remove(workspace, id) {
        return Ok(());
    }
    config::replace_doc(
        settings,
        McpSecrets::NAMESPACE,
        SettingsScope::User,
        &snapshot.revision,
        document,
        cancel,
    )
    .await?;
    Ok(())
}

async fn remove_secret_if(
    settings: &Arc<Settings>,
    workspace: &str,
    id: &str,
    generation: &str,
    cancel: &CancellationToken,
) -> Result<()> {
    loop {
        let snapshot = config::read_doc::<McpSecrets>(
            settings,
            McpSecrets::NAMESPACE,
            SettingsScope::User,
            cancel,
        )
        .await?;
        let Some(current) = snapshot.document.get(workspace, id) else {
            return Ok(());
        };
        if current.generation != generation {
            return Ok(());
        }
        let mut document = snapshot.document;
        document.remove(workspace, id);
        match config::replace_doc(
            settings,
            McpSecrets::NAMESPACE,
            SettingsScope::User,
            &snapshot.revision,
            document,
            cancel,
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(SettingsError::Conflict) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

async fn set_project_enabled(
    settings: &Arc<Settings>,
    source: SettingsScope,
    id: &str,
    enabled: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    let workspace = config::workspace(settings, source)?;
    loop {
        let current = config::read_doc::<McpProjectEnablement>(
            settings,
            McpProjectEnablement::NAMESPACE,
            SettingsScope::User,
            cancel,
        )
        .await?;
        let mut record = current.document;
        if !record.set(&workspace, id, enabled) {
            return Ok(());
        }
        match config::replace_doc(
            settings,
            McpProjectEnablement::NAMESPACE,
            SettingsScope::User,
            &current.revision,
            record,
            cancel,
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(SettingsError::Conflict) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

pub struct McpPlugin {
    home_root: usize,
    platform_home: Option<std::path::PathBuf>,
    max_inline_text_bytes: usize,
    settings: Key<Settings>,
    publication: Key<publication::Publication>,
    files: Key<FileStorage>,
    methods: Key<crate::methods::ManagementMethods>,
    parts: Key<dim_agent_runtime::PartRegistry>,
    credentials: Key<CredentialVariables>,
}
impl McpPlugin {
    pub fn new(names: &Names<'_>, home_root: usize) -> rutis::Result<Self> {
        Ok(Self {
            home_root,
            platform_home: None,
            max_inline_text_bytes: DEFAULT_MAX_INLINE_TEXT_BYTES,
            settings: names.key()?,
            publication: Key::of(),
            files: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            credentials: names.key()?,
        })
    }

    pub fn with_platform_home(mut self, home: Option<std::path::PathBuf>) -> Self {
        self.platform_home = home;
        self
    }

    pub fn with_max_inline_text_bytes(mut self, bytes: usize) -> Self {
        self.max_inline_text_bytes = bytes;
        self
    }
}
impl DynPlugin for McpPlugin {
    fn name(&self) -> &str {
        "Mcp"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.publication.erase(),
            self.files.erase(),
            self.methods.erase(),
            self.parts.erase(),
            self.credentials.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let publication = ctx.require_at(&self.publication)?;
            let files = ctx.require_at(&self.files)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let credentials = ctx.require_at(&self.credentials)?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                McpSettings::declaration(),
                McpSettings::check,
            )?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                McpProjectEnablement::declaration(),
                McpProjectEnablement::check,
            )?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                McpPluginServers::declaration(),
                McpPluginServers::check,
            )?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                McpSecrets::declaration(),
                McpSecrets::check,
            )?;
            let policy = publication.policy();
            let auth = McpAuth::new(files, self.home_root).map_err(ErrorKind::PluginFailed)?;
            let service = Arc::new(McpService {
                settings,
                credentials,
                refused: Mutex::default(),
                publication,
                stopping: ctx.cancellation_token(),
                gate: Mutex::default(),
                tasks: TaskTracker::new(),
            });
            let (owner, closing) = (service.clone(), auth.clone());
            ctx.effect(move || async move {
                {
                    let _guard = owner.gate.lock().unwrap();
                    owner.tasks.close();
                }
                owner.tasks.wait().await;
                closing.close().await;
                Ok(())
            })?;
            management::provide(
                ctx,
                &methods,
                service.clone(),
                service.settings.clone(),
                auth.clone(),
                self.platform_home.clone(),
            )?;
            ctx.provide_as::<McpAuth>(auth)?;
            ctx.provide_at(
                management_key(),
                Arc::new(McpOperations::new(service.clone())),
            )?;
            ctx.provide_as::<McpService>(service)?;
            let max_inline_text_bytes = self.max_inline_text_bytes;
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "McpSession",
                move |mount| {
                    Ok(Some(Box::new(
                        McpSessionPlugin::new(mount.names)?
                            .with_max_inline_text_bytes(max_inline_text_bytes),
                    )))
                },
            )?;
            parts.register(
                ctx,
                dim_agent_runtime::PartScope::Session,
                "TemporaryMcp",
                move |mount| {
                    Ok(Some(Box::new(temporary::TemporaryMcp::new(
                        mount.names,
                        policy,
                        max_inline_text_bytes,
                    )?)))
                },
            )?;
            Ok(Effect::Done)
        })
    }
}
