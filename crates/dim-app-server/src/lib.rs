pub mod agents;
pub mod cli;
pub mod collaboration;
pub mod connection;
#[cfg(test)]
#[path = "../tests/fixtures/content_encoding.rs"]
mod content_encoding_fixture;
pub mod environment;
pub mod mcp;
pub mod methods;
pub mod permissions;
pub mod plugin_manager;
#[cfg(test)]
#[path = "../tests/fixtures/postgres_request.rs"]
mod postgres_request_fixture;
pub mod protocol;
pub mod provider;
pub mod settings;
pub mod storage;
mod transport;
pub mod ui;
pub(crate) mod web;

use agents::{AgentIndex, AgentsPlugin};
pub use agents::{
    CallRequest, DefaultBranchReply, ExistsReply, HistoryPage, HistoryRequest, LaunchModelRequest,
    LaunchOrigin, LaunchReply, LaunchRequest, SessionDeleted, SessionPermissions, SessionRef,
    SessionRequest, Sessions, SessionsError, SessionsErrorKind,
};
#[cfg(feature = "testing")]
pub use agents::{SessionsTestBackend, sessions_from_test_backend};
use collaboration::CollaborationPlugin;
pub use collaboration::{CollaborationMembers, MemberCall, MemberError, MemberReply};
#[cfg(feature = "testing")]
pub use connection::control::AssemblyProbe;
#[cfg(feature = "testing")]
pub use connection::control::PublicationHold;
use connection::control::ServerControlPlugin;
pub use connection::control::{
    ProcessActivity, ProcessActivityError, ProcessFault, ProcessPublication, ShutdownError,
    ShutdownReply, ShutdownRequest,
};
pub use connection::{CallChannel, CallChannelError, ClosedRequest, NotifyRequest};
use connection::{ConnectionHub, ConnectionPlugin, RpcPlugin};
use dim_agent_capabilities::methods::RpcError;
use dim_agent_runtime::{
    Agent, AgentBuilder, AgentError, Modules, SessionConfig, StartupProgress, register_part,
    wait_active,
};
use plugin_manager::session_typescript::{RuntimeState, RuntimeStatus};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberView, Key};
use rutis_loader::runtime::SessionRows;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use transport::TransportPlugin;
pub use transport::{BoundAddresses, ListenAddresses, ListenAddressesError};

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub unix_path: Option<PathBuf>,
    pub pipe_name: Option<String>,
    pub websocket_address: Option<SocketAddr>,
    pub database_path: Option<PathBuf>,
    pub offline_migration: storage::OfflineMigration,
    pub session_postgres_url_file: Option<PathBuf>,
    pub blob_store: storage::BlobStoreConfig,
    pub output_root: Option<PathBuf>,
    pub target_home: Option<PathBuf>,
    pub product_home: Option<PathBuf>,
    pub platform_home: Option<PathBuf>,
    pub secrets_store: Option<PathBuf>,
    pub secrets_key_file: Option<PathBuf>,
    pub managed_provider: Option<provider::managed_provider::ManagedProviderRow>,
    pub session_typescript: Option<plugin_manager::session_typescript::SessionTypeScriptConfig>,
    pub daemon_profile: protocol::DaemonProfile,
    pub session_execution: bool,
    pub tool_modes: Vec<dim_agent_types::ToolMode>,
    pub model_catalog: Option<Arc<dim_agent_aimux::AimuxModels>>,
    pub compaction_settings:
        dim_agent_capabilities::context::compaction_settings::CompactionSettingsBinding,
    pub provider_routes: provider::ProviderRouteCell,
    pub provider_adoption: provider::CatalogAdoption,
    pub user_agent: Option<String>,
    pub file_roots: Vec<PathBuf>,
    pub workspace_boundary: Option<dim_agent_capabilities::host_platform::FileToolBoundary>,
    pub session_defaults: SessionConfig,
    pub hello_timeout: Duration,
    pub write_timeout: Duration,
    pub startup_timeout: Duration,
    pub idle_unload_after: Duration,
    pub web_assets: Option<PathBuf>,
    pub plugin_defaults: Option<PathBuf>,
    pub plugin_configs: BTreeMap<String, Value>,
    pub plugin_files: Option<PathBuf>,
    pub plugin_tools: bool,
    pub mcp_disable_local_stdio: bool,
    pub mcp_max_inline_text_bytes: usize,
    pub code_mode: Option<dim_codemode::CodeModeConfig>,
    pub peer_id: Option<String>,
    pub expose_env: Option<String>,
    pub go_plugin_dirs: Vec<PathBuf>,
    pub links_file: Option<PathBuf>,
    pub link_rows: Vec<connection::links::LinkRow>,
    pub bridge_file: Option<PathBuf>,
    pub bridge: Option<connection::links::bridge::BridgeConfig>,
    pub sharing_helper: Option<PathBuf>,
    #[cfg(feature = "testing")]
    pub publication_hold: Option<Arc<PublicationHold>>,
    #[cfg(feature = "testing")]
    pub assembly_probe: Option<Arc<AssemblyProbe>>,
    #[cfg(feature = "testing")]
    pub submission_probe: Option<Arc<SubmissionProbe>>,
    #[cfg(feature = "testing")]
    pub write_failure: Option<std::io::ErrorKind>,
    #[cfg(feature = "testing")]
    pub testing_migration_fault: Option<fn(&str) -> dim_agent_runtime::Result<()>>,
    #[cfg(feature = "testing")]
    pub testing_startup_clock: Option<dim_agent_runtime::TestStartupClock>,
    #[cfg(feature = "testing")]
    pub image_decode_budget:
        Option<Arc<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>>,
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            unix_path: None,
            pipe_name: None,
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            database_path: None,
            offline_migration: storage::OfflineMigration::default(),
            session_postgres_url_file: None,
            blob_store: storage::BlobStoreConfig::default(),
            output_root: None,
            target_home: None,
            product_home: None,
            platform_home: None,
            secrets_store: None,
            secrets_key_file: None,
            managed_provider: None,
            session_typescript: None,
            daemon_profile: protocol::DaemonProfile::Mock,
            session_execution: true,
            tool_modes: vec![],
            model_catalog: None,
            compaction_settings: Default::default(),
            provider_routes: Default::default(),
            provider_adoption: Default::default(),
            user_agent: None,
            file_roots: vec![],
            workspace_boundary: None,
            session_defaults: SessionConfig::default(),
            hello_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(10),
            startup_timeout: Duration::from_secs(10),
            idle_unload_after: Duration::from_secs(60),
            web_assets: None,
            plugin_defaults: None,
            plugin_configs: BTreeMap::new(),
            plugin_files: None,
            plugin_tools: true,
            mcp_disable_local_stdio: false,
            mcp_max_inline_text_bytes: mcp::DEFAULT_MAX_INLINE_TEXT_BYTES,
            code_mode: None,
            peer_id: None,
            expose_env: None,
            go_plugin_dirs: Vec::new(),
            links_file: None,
            link_rows: Vec::new(),
            bridge_file: None,
            bridge: None,
            sharing_helper: None,
            #[cfg(feature = "testing")]
            publication_hold: None,
            #[cfg(feature = "testing")]
            assembly_probe: None,
            #[cfg(feature = "testing")]
            submission_probe: None,
            #[cfg(feature = "testing")]
            write_failure: None,
            #[cfg(feature = "testing")]
            testing_migration_fault: None,
            #[cfg(feature = "testing")]
            testing_startup_clock: None,
            #[cfg(feature = "testing")]
            image_decode_budget: None,
        }
    }
}
impl ServerConfig {
    pub(crate) fn local_execution(&self) -> bool {
        self.session_execution && self.protected_profile()
    }

    pub(crate) fn protected_profile(&self) -> bool {
        self.product_home.is_some() || self.model_catalog.is_some()
    }

    pub(crate) async fn local_session_cwd(
        &self,
        cwd: &str,
    ) -> std::result::Result<String, RpcError> {
        let resolved = protocol::session_cwd(cwd).await?;
        self.check_local_cwd(Path::new(&resolved))?;
        Ok(resolved)
    }

    pub(crate) fn check_local_cwd(
        &self,
        cwd: &Path,
    ) -> std::result::Result<(), dim_agent_capabilities::methods::RpcError> {
        let Some(boundary) = &self.workspace_boundary else {
            return Ok(());
        };
        let canonical = std::fs::canonicalize(cwd).map_err(|_| {
            dim_agent_capabilities::methods::RpcError::invalid(
                "cwd is outside the configured workspace roots",
            )
        })?;
        let within = boundary.write_space().any(|root| {
            std::fs::canonicalize(root)
                .map(|root| canonical.starts_with(root))
                .unwrap_or_else(|_| canonical.starts_with(root))
        });
        if within {
            Ok(())
        } else {
            Err(dim_agent_capabilities::methods::RpcError::invalid(
                "cwd is outside the configured workspace roots",
            ))
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("server I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("App Server runtime: {0}")]
    Runtime(#[from] dim_agent_runtime::AgentError),
    #[error("server task: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("invalid server configuration: {0}")]
    Configuration(String),
    #[error("{cause}; cleanup: {cleanup}")]
    Cleanup {
        cause: Box<ServerError>,
        cleanup: dim_agent_runtime::AgentError,
    },
}
pub type Result<T> = std::result::Result<T, ServerError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    Graceful,
    Forced,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct UnregisteredRemovalHold {
    pub reached: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct WorktreeCreationHold {
    pub reached: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub abandon: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct SubmissionProbe {
    pub hold_search: std::sync::atomic::AtomicBool,
    pub searching: tokio::sync::Notify,
    pub resume: tokio::sync::Notify,
    pub matched: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct FollowHold {
    pub waiting: tokio::sync::Notify,
    pub cancelled: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct BranchesHold {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct AttachCheckHold {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct AttachRegistrationHold {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct AttachPublishHold {
    pub(crate) after_reply: bool,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
pub struct ThreadTestHold {
    entered_tx: tokio::sync::watch::Sender<bool>,
    entered_rx: tokio::sync::watch::Receiver<bool>,
    release_tx: tokio::sync::watch::Sender<bool>,
    release_rx: tokio::sync::watch::Receiver<bool>,
}
#[cfg(feature = "testing")]
impl ThreadTestHold {
    pub(crate) fn new() -> Self {
        let (entered_tx, entered_rx) = tokio::sync::watch::channel(false);
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        Self {
            entered_tx,
            entered_rx,
            release_tx,
            release_rx,
        }
    }
    pub(crate) fn mark_entered(&self) {
        let _ = self.entered_tx.send(true);
    }
    pub async fn wait_entered(&self) {
        let mut rx = self.entered_rx.clone();
        let _ = rx.wait_for(|&entered| entered).await;
    }
    pub fn release(&self) {
        let _ = self.release_tx.send(true);
    }
    pub(crate) async fn wait_released(&self) {
        let mut rx = self.release_rx.clone();
        let _ = rx.wait_for(|&released| released).await;
    }
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct CloseHold {
    pub admission: tokio::sync::Notify,
    pub waiting: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}
#[cfg(feature = "testing")]
impl CloseHold {
    pub async fn wait(&self) {
        self.waiting.notify_one();
        self.release.notified().await;
    }
    pub fn release(&self) {
        self.release.notify_one();
    }
}

pub struct RunningServer {
    pub unix_path: Option<PathBuf>,
    pub pipe_name: Option<String>,
    pub websocket_address: Option<SocketAddr>,
    root: Ctx,
    config: Arc<ServerConfig>,
    processes: Processes,
    control: Arc<ProcessActivity>,
    task: Option<JoinHandle<Result<ShutdownReason>>>,
}
impl RunningServer {
    pub fn shutdown(&self) {
        crate::connection::control::request_shutdown(&self.control, false);
    }
    pub fn shutdown_signal(&self) -> CancellationToken {
        crate::connection::control::closing_token(&self.control)
    }
    pub async fn restart(&self, plugin: &str) -> Result<()> {
        #[cfg(windows)]
        let plugin = if plugin == "Transport" && self.pipe_name.is_some() {
            "Connection"
        } else {
            plugin
        };
        if !RESTARTABLE.contains(&plugin) {
            return Err(ServerError::Configuration(format!(
                "process plugin {plugin} cannot be restarted"
            )));
        }
        match self.processes.loader.restart(plugin).await {
            Err(rutis_loader::LoaderError::UnknownEntry(_)) => {
                return Err(ServerError::Configuration(format!(
                    "process plugin {plugin} is not registered"
                )));
            }
            Err(rutis_loader::LoaderError::Rejected { error, .. }) => {
                return Err(ServerError::Runtime(error.into()));
            }
            Err(error) => return Err(ServerError::Runtime(AgentError::Build(error.to_string()))),
            Ok(()) => {}
        }
        self.processes
            .wait_active(&self.root, self.config.startup_timeout)
            .await?;
        Ok(())
    }
    pub fn agent(&self) -> Option<Agent> {
        self.root
            .get::<AgentIndex>()
            .and_then(|index| index.default_host())
            .map(|host| host.agent.clone())
    }
    pub fn diagnostics(&self) -> rutis::host::diagnostics::RuntimeDiagnostics {
        self.root.diagnostics()
    }
    pub fn service<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.root.get::<T>()
    }
    pub fn root(&self) -> &Ctx {
        &self.root
    }
    pub fn bridge_address(&self) -> Option<SocketAddr> {
        self.root
            .get::<connection::links::bridge::BridgeMux>()
            .and_then(|mux| mux.listen_address())
    }
    pub async fn export_session(
        &self,
        params: protocol::SessionExport,
    ) -> std::result::Result<protocol::SessionExportResult, RpcError> {
        agents::portable::export_session(self, params).await
    }
    pub async fn import_session(
        &self,
        params: protocol::SessionImport,
    ) -> std::result::Result<protocol::SessionImportResult, RpcError> {
        agents::portable::import_session(self, params).await
    }
    pub fn host_dispatch(
        &self,
        name: &str,
    ) -> Option<Arc<dyn rutis_bridge::session::HostDispatch>> {
        self.root.get_at(&rutis_bridge::session::host_key(name))
    }
    #[cfg(feature = "testing")]
    pub fn managed_worktrees_face(&self) -> Option<Arc<dyn rutis_bridge::session::HostDispatch>> {
        let key = rutis_bridge::session::host_key("managedWorktrees");
        self.root.get_at(&key)
    }
    #[cfg(feature = "testing")]
    pub fn notify(
        &self,
        session_id: &str,
        notice: dim_agent_capabilities::host::session_broadcast::SessionNotice,
    ) {
        dim_agent_capabilities::host::session_broadcast::notify(&self.root, session_id, notice);
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_unregistered_removal(&self) -> Option<Arc<UnregisteredRemovalHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_unregistered_removal())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_external_driver_unload(&self) -> Option<Arc<UnregisteredRemovalHold>> {
        self.root
            .get::<agents::external_agents::ExternalTurnRegistry>()
            .map(|registry| registry.hold_next_driver_unload())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_external_driver_publish(&self) -> Option<Arc<UnregisteredRemovalHold>> {
        self.root
            .get::<agents::AgentIndex>()
            .map(|index| index.hold_next_external_publish())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_removal(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_recorded_removal())
    }

    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_handoff(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_handoff())
    }
    #[cfg(feature = "testing")]
    pub fn prefer_next_worktree_task_id(&self, task_id: &str) -> bool {
        match self.root.get::<environment::worktrees::ManagedWorktrees>() {
            Some(managed) => {
                managed.prefer_next_task_id(task_id);
                true
            }
            None => false,
        }
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_creation(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_creation())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_creation_check(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_creation_check())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_rollback(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_rollback())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_worktree_source(&self) -> Option<Arc<WorktreeCreationHold>> {
        self.root
            .get::<environment::worktrees::ManagedWorktrees>()
            .map(|managed| managed.hold_next_source())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_thread_lookup(&self) -> Option<Arc<ThreadTestHold>> {
        self.root
            .get::<agents::threads::Threads>()
            .map(|threads| threads.hold_next_lookup())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_thread_read(&self) -> Option<Arc<ThreadTestHold>> {
        self.root
            .get::<agents::threads::Threads>()
            .map(|threads| threads.hold_next_read())
    }
    #[cfg(feature = "testing")]
    pub fn record_next_thread_lookup_reads(
        &self,
    ) -> Option<Arc<std::sync::Mutex<storage::ThreadLookupReadTrace>>> {
        self.root
            .get::<agents::threads::Threads>()
            .map(|threads| threads.record_next_lookup_reads())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_follow(&self) -> Option<Arc<FollowHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_follow())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_branches(&self) -> Option<Arc<BranchesHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_branches())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_attach_check(&self) -> Option<Arc<AttachCheckHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_attach_check())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_attach_registration(&self) -> Option<Arc<AttachRegistrationHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_attach_registration())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_attach_publish(&self) -> Option<Arc<AttachPublishHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_attach_publish(false))
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_attach_replay(&self) -> Option<Arc<AttachPublishHold>> {
        self.root
            .get::<ConnectionHub>()
            .map(|hub| hub.hold_next_attach_publish(true))
    }
    #[cfg(feature = "testing")]
    pub fn fail_next_attach_before_registration(&self) {
        if let Some(hub) = self.root.get::<ConnectionHub>() {
            hub.fail_next_attach_before_registration();
        }
    }
    #[cfg(feature = "testing")]
    pub fn uses(&self, session_id: &str) -> usize {
        self.root
            .get::<AgentIndex>()
            .map_or(0, |index| index.uses(session_id))
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_close(&self) -> Option<Arc<CloseHold>> {
        self.root
            .get::<AgentIndex>()
            .map(|index| index.hold_next_close())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_fork_prompt(&self) -> Option<Arc<ThreadTestHold>> {
        self.root
            .get::<AgentIndex>()
            .map(|index| index.hold_next_fork_prompt())
    }
    #[cfg(feature = "testing")]
    pub fn hold_next_catalog_read(&self) -> Option<Arc<ThreadTestHold>> {
        self.root
            .get::<AgentIndex>()
            .map(|index| index.hold_next_catalog_read())
    }
    #[cfg(feature = "testing")]
    pub fn session_slot_counts(&self) -> Option<(usize, usize)> {
        self.root
            .get::<AgentIndex>()
            .map(|index| index.session_slot_counts())
    }
    #[cfg(feature = "testing")]
    pub fn has_session_slot(&self, session_id: &str) -> bool {
        self.root
            .get::<AgentIndex>()
            .is_some_and(|index| index.has_session_slot(session_id))
    }
    #[cfg(feature = "testing")]
    pub async fn unload_idle_sessions(&self) {
        if let Some(index) = self.root.get::<AgentIndex>() {
            index.unload_idle_now().await;
        }
    }
    #[cfg(feature = "testing")]
    pub async fn close_session(&self, session_id: &str) -> dim_agent_runtime::Result<()> {
        self.root
            .get::<AgentIndex>()
            .expect("the Agents index")
            .close_session(session_id)
            .await
    }
    pub async fn join(mut self) -> Result<ShutdownReason> {
        self.task.take().expect("server task").await?
    }
}
impl Drop for RunningServer {
    fn drop(&mut self) {
        crate::connection::control::request_shutdown(&self.control, false);
    }
}

pub const RESTARTABLE: [&str; 6] = [
    "Rpc",
    "Connection",
    "Transport",
    "Agents",
    "Mcp",
    "Modality",
];

struct Processes {
    loader: rutis_loader::Loader,
    view: FiberView,
    runtime_rows: Vec<RuntimeRow>,
    required: Vec<String>,
}

struct RuntimeRow {
    row: &'static str,
    key: Key<SessionRows>,
}
impl Processes {
    fn views(&self) -> Vec<FiberView> {
        let rows = self
            .loader
            .entries()
            .into_iter()
            .filter(|entry| {
                self.required.contains(&entry.id)
                    && entry.parent.is_none()
                    && entry.instance.is_none()
            })
            .filter_map(|entry| entry.view);
        std::iter::once(self.view.clone()).chain(rows).collect()
    }

    fn roots(&self) -> Vec<rutis::host::PluginId> {
        std::iter::once(self.view.id)
            .chain(
                self.loader
                    .entries()
                    .into_iter()
                    .filter(|entry| entry.parent.is_none() && entry.instance.is_none())
                    .filter_map(|entry| entry.view.map(|view| view.id)),
            )
            .collect()
    }

    async fn wait_active(&self, root: &Ctx, timeout: Duration) -> dim_agent_runtime::Result<()> {
        let mut progress = StartupProgress::new(root, timeout)?;
        match progress.wait(self.ready(root), || self.roots()).await {
            Some(result) => result,
            None => Err(self.timed_out(root).await),
        }
    }

    async fn ready(&self, root: &Ctx) -> dim_agent_runtime::Result<()> {
        loop {
            let views = self.views();
            let mut ready = true;
            for view in &views {
                let snapshot = view.watch().borrow().clone();
                match snapshot.state {
                    rutis::host::FiberState::Active => {}
                    rutis::host::FiberState::Failed => {
                        return Err(snapshot.error.map(AgentError::from).unwrap_or_else(|| {
                            AgentError::Build(format!("{}: Failed", view.name()))
                        }));
                    }
                    _ => ready = false,
                }
            }
            let mut down = Vec::new();
            for row in &self.runtime_rows {
                if root.get_at(&row.key).is_some() {
                    continue;
                }
                ready = false;
                if let Some(status) = root.get_at(&RuntimeStatus::key(row.row))
                    && let RuntimeState::Down(reason) = status.state()
                {
                    down.push(format!("{}: {reason}", row.row));
                }
            }
            if !down.is_empty() {
                return Err(AgentError::Build(format!(
                    "runtime rows are down: {}",
                    down.join("; ")
                )));
            }
            if ready {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn timed_out(&self, root: &Ctx) -> AgentError {
        let missing: Vec<_> = self
            .runtime_rows
            .iter()
            .filter(|row| root.get_at(&row.key).is_none())
            .map(|row| {
                let state = match root
                    .get_at(&RuntimeStatus::key(row.row))
                    .map(|status| status.state())
                {
                    Some(RuntimeState::Down(reason)) => reason,
                    Some(RuntimeState::Ready) => "ready".to_owned(),
                    Some(RuntimeState::Starting) | None => "starting".to_owned(),
                };
                format!("{}: {state}", row.row)
            })
            .collect();
        if !missing.is_empty() {
            return AgentError::Build(format!(
                "runtime rows were not released: {}",
                missing.join("; ")
            ));
        }
        wait_active(
            root,
            &self.views(),
            Duration::ZERO,
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap_or_else(|| AgentError::Build(timed_out_message(root)))
    }
}

const INACTIVE_ROW_LIMIT: usize = 8;

fn timed_out_message(root: &Ctx) -> String {
    let mut inactive: Vec<_> = root
        .diagnostics()
        .plugins
        .into_iter()
        .filter(|plugin| plugin.state != rutis::host::FiberState::Active)
        .map(|plugin| {
            let unmet: Vec<_> = plugin
                .injects
                .iter()
                .filter(|dependency| {
                    dependency.status != rutis::host::diagnostics::DependencyStatus::Ready
                })
                .map(|dependency| format!("{} {:?}", dependency.key.describe(), dependency.status))
                .collect();
            format!("{} {:?} [{}]", plugin.name, plugin.state, unmet.join(", "))
        })
        .collect();
    if inactive.len() > INACTIVE_ROW_LIMIT {
        let hidden = inactive.len() - INACTIVE_ROW_LIMIT;
        inactive.truncate(INACTIVE_ROW_LIMIT);
        inactive.push(format!("and {hidden} more"));
    }
    if inactive.is_empty() {
        "process assembly timed out".to_owned()
    } else {
        format!("process assembly timed out: {}", inactive.join("; "))
    }
}

struct Startup {
    root: Ctx,
    control: Arc<ProcessActivity>,
    armed: bool,
}
impl Drop for Startup {
    fn drop(&mut self) {
        if self.armed {
            crate::connection::control::request_shutdown(&self.control, false);
            let shutdown = self.root.shutdown();
            self.root.handle().spawn(async move {
                if let Err(error) = shutdown.await {
                    tracing::error!(%error, "Cancelled App Server startup cleanup failed");
                }
            });
        }
    }
}

pub async fn serve(mut builder: AgentBuilder, mut config: ServerConfig) -> Result<RunningServer> {
    if config.managed_provider.is_some() && config.product_home.is_none() {
        return Err(ServerError::Configuration(
            "managed providers require a product home".into(),
        ));
    }
    if config.model_catalog.is_some() && config.product_home.is_some() {
        return Err(ServerError::Configuration(
            "configured and product model providers are mutually exclusive".into(),
        ));
    }
    if config.model_catalog.is_some()
        && config.target_home.is_none()
        && config.database_path.is_none()
    {
        return Err(ServerError::Configuration(
            "configured execution requires --home or --database for persistent settings".into(),
        ));
    }
    if config.product_home.is_some() {
        config.daemon_profile = protocol::DaemonProfile::Product;
    }
    builder.require_part("AgentsSession");
    builder.require_part(dim_agent_capabilities::agent_loop::environment_clients::BRANCH_PART);
    #[cfg(not(unix))]
    if config.unix_path.is_some() {
        return Err(ServerError::Configuration(
            "Unix sockets are unavailable on this platform".into(),
        ));
    }
    #[cfg(not(windows))]
    if config.pipe_name.is_some() {
        return Err(ServerError::Configuration(
            "Windows named pipes are unavailable on this platform".into(),
        ));
    }
    if config.unix_path.is_none()
        && config.pipe_name.is_none()
        && config.websocket_address.is_none()
    {
        return Err(ServerError::Configuration(
            "at least one listener is required".into(),
        ));
    }
    if config.idle_unload_after.is_zero() {
        return Err(ServerError::Configuration(
            "the idle unload grace period must be positive".into(),
        ));
    }
    if config.mcp_max_inline_text_bytes == 0 {
        return Err(ServerError::Configuration(
            "mcp_max_inline_text_bytes must be positive".into(),
        ));
    }
    if let Some(code_mode) = &config.code_mode {
        code_mode
            .validate()
            .map_err(|error| ServerError::Configuration(error.to_string()))?;
    }
    let expose_target = config
        .expose_env
        .as_deref()
        .map(dim_agent_capabilities::environment::MountTarget::remote)
        .transpose()
        .map_err(|error| ServerError::Configuration(error.to_string()))?;
    if expose_target.is_some() && !config.local_execution() {
        return Err(ServerError::Configuration(
            "--expose-env requires local execution".into(),
        ));
    }
    let peer_name = config
        .peer_id
        .as_deref()
        .or_else(|| expose_target.as_ref().map(|target| target.as_str()))
        .unwrap_or("dim-daemon");
    let peer = rutis_bridge::PeerId::new(peer_name).map_err(|error| {
        ServerError::Configuration(format!("invalid peer id {peer_name:?}: {error}"))
    })?;
    if config.bridge.is_some() && config.bridge_file.is_some() {
        return Err(ServerError::Configuration(
            "bridge and bridge_file are mutually exclusive".into(),
        ));
    }
    let bridge_storage_path = config.bridge_file.clone();
    let bridge_config = match (&config.bridge, &config.bridge_file) {
        (Some(cfg), None) => Some(cfg.clone()),
        (None, Some(path)) => Some(
            connection::links::bridge::read_bridge_config(path)
                .map_err(|error| ServerError::Configuration(error.to_string()))?,
        ),
        (None, None) => None,
        (Some(_), Some(_)) => unreachable!(),
    };
    if let Some(cfg) = &bridge_config {
        cfg.validate(Some(&peer))
            .map_err(|error| ServerError::Configuration(error.to_string()))?;
    }
    if config.file_roots.is_empty() {
        config
            .file_roots
            .push(PathBuf::from(&config.session_defaults.cwd));
    }
    if let Some(home) = &config.target_home {
        if config.database_path.is_some() {
            return Err(ServerError::Configuration(
                "target_home and database_path are mutually exclusive".into(),
            ));
        }
        create_private_directory(home)?;
        let home = std::fs::canonicalize(home)?;
        config.database_path = Some(home.join("dimcode.sqlite"));
        config.file_roots.push(home.clone());
        config.target_home = Some(home);
    }
    if config.session_postgres_url_file.is_some() && config.database_path.is_none() {
        return Err(ServerError::Configuration(
            "PostgreSQL Session storage requires a local database or target home".into(),
        ));
    }
    let configured_blob_store: Option<Arc<dyn storage::BlobStore>> = match &config.blob_store {
        storage::BlobStoreConfig::LocalFs => None,
        storage::BlobStoreConfig::S3(s3_config) => {
            if config.database_path.is_none() {
                return Err(ServerError::Configuration(
                    "S3 blob storage requires a local database or target home".into(),
                ));
            }
            Some(Arc::new(
                storage::S3BlobStore::from_config(s3_config).map_err(ServerError::Configuration)?,
            ))
        }
    };
    let mut file_roots = Vec::new();
    for root in &config.file_roots {
        let root = std::fs::canonicalize(root)?;
        if !file_roots.contains(&root) {
            file_roots.push(root);
        }
    }
    config.file_roots = file_roots;
    let product_root = if let Some(home) = &config.product_home {
        std::fs::create_dir_all(home)?;
        let home = std::fs::canonicalize(home)?;
        let index = match config.file_roots.iter().position(|root| root == &home) {
            Some(index) => index,
            None => {
                config.file_roots.push(home.clone());
                config.file_roots.len() - 1
            }
        };
        if config.database_path.is_none() {
            return Err(ServerError::Configuration(
                "product home requires native storage".into(),
            ));
        }
        config.product_home = Some(home);
        Some(index)
    } else {
        None
    };
    let execution_root = if config.local_execution() {
        let cwd = std::env::current_dir()?;
        let home = config
            .product_home
            .clone()
            .or_else(|| config.target_home.clone())
            .or_else(|| {
                cwd.join(config.database_path.as_ref()?)
                    .parent()
                    .map(PathBuf::from)
            })
            .ok_or_else(|| ServerError::Configuration("database must name a file".into()))?;
        create_private_directory(&home)?;
        let home = std::fs::canonicalize(home)?;
        Some(
            match config.file_roots.iter().position(|root| root == &home) {
                Some(index) => index,
                None => {
                    config.file_roots.push(home);
                    config.file_roots.len() - 1
                }
            },
        )
    } else {
        None
    };
    if let Some(index) = execution_root {
        let legacy = config.file_roots[index].join("host-isolation.json");
        if legacy.is_file() {
            eprintln!(
                "Ignoring {}: command isolation is a user setting in /settings > Command sandbox; delete the file.",
                legacy.display()
            );
        }
    }
    let plugin_home = config
        .product_home
        .clone()
        .or_else(|| config.target_home.clone());
    let plugin_root = match &config.plugin_files {
        Some(root) => {
            create_private_directory(root)?;
            let root = std::fs::canonicalize(root)?;
            let index = match config
                .file_roots
                .iter()
                .position(|candidate| candidate == &root)
            {
                Some(index) => index,
                None => {
                    config.file_roots.push(root);
                    config.file_roots.len() - 1
                }
            };
            Some(index)
        }
        None => plugin_home.as_ref().and_then(|home| {
            config
                .file_roots
                .iter()
                .position(|candidate| candidate == home)
        }),
    };
    let plugin_files = plugin_root.map(|index| config.file_roots[index].clone());
    let session_files_root = match &config.database_path {
        Some(path) => {
            let directory = std::env::current_dir()?
                .join(path)
                .parent()
                .map(PathBuf::from)
                .ok_or_else(|| ServerError::Configuration("database must name a file".into()))?;
            create_private_directory(&directory)?;
            let directory = std::fs::canonicalize(directory)?;
            Some(
                match config.file_roots.iter().position(|root| root == &directory) {
                    Some(index) => index,
                    None => {
                        config.file_roots.push(directory);
                        config.file_roots.len() - 1
                    }
                },
            )
        }
        None => None,
    };
    let links_storage_path = config
        .links_file
        .clone()
        .or_else(|| plugin_home.as_ref().map(|home| home.join("links.json")));
    let mut initial_link_rows = match &links_storage_path {
        Some(path) => {
            connection::links::read_links_file(path).map_err(ServerError::Configuration)?
        }
        None => Vec::new(),
    };
    if !config.link_rows.is_empty() {
        connection::links::validate_link_rows(&config.link_rows)
            .map_err(ServerError::Configuration)?;
        for row in &config.link_rows {
            match initial_link_rows
                .iter_mut()
                .find(|existing| existing.id == row.id)
            {
                Some(existing) => *existing = row.clone(),
                None => initial_link_rows.push(row.clone()),
            }
        }
    }
    let mut go_dirs = config.go_plugin_dirs.clone();
    if let Some(home) = &plugin_home {
        let default_dir = home.join("link-plugins");
        if !go_dirs.contains(&default_dir) {
            go_dirs.push(default_dir);
        }
    }
    let go_project_dir = plugin_home
        .clone()
        .or_else(|| {
            links_storage_path
                .as_ref()
                .and_then(|path| path.parent().map(PathBuf::from))
        })
        .unwrap_or_else(|| config.file_roots[0].clone());
    if let Some(home) = &config.platform_home {
        if home.exists() && !home.is_dir() {
            return Err(ServerError::Configuration(format!(
                "--platform-home {} is not a directory",
                home.display()
            )));
        }
        create_private_directory(home).map_err(|error| {
            ServerError::Configuration(format!(
                "Cannot create --platform-home {}: {error}",
                home.display()
            ))
        })?;
        let canonical = std::fs::canonicalize(home)?;
        if !canonical.is_dir() {
            return Err(ServerError::Configuration(format!(
                "--platform-home {} is not a directory",
                home.display()
            )));
        }
        config.platform_home = Some(canonical);
    }
    if let Some(boundary) = &config.workspace_boundary {
        config.workspace_boundary = Some(boundary.canonicalize()?);
    }
    if config.secrets_key_file.is_some() && config.secrets_store.is_none() {
        return Err(ServerError::Configuration(
            "--secrets-key-file requires --secrets-store".into(),
        ));
    }
    if config.secrets_store.is_some() && product_root.is_none() {
        return Err(ServerError::Configuration(
            "--secrets-store requires --product-home".into(),
        ));
    }
    let secret_store = match &config.secrets_store {
        Some(path) => Some(Arc::new(
            provider::EncryptedSecretStore::open(path.clone(), config.secrets_key_file.clone())
                .map_err(|error| ServerError::Configuration(error.to_string()))?,
        )),
        None => None,
    };
    if let (Some(store), Some(boundary)) = (&secret_store, &config.workspace_boundary) {
        for protected in store.protected_paths() {
            let canonical_protected =
                dim_agent_capabilities::host_platform::canonical_prefix(protected.clone())
                    .unwrap_or(protected);
            if boundary
                .write_space()
                .any(|root| canonical_protected.starts_with(root))
            {
                return Err(ServerError::Configuration(
                    "--secrets-store paths must lie outside configured workspace roots".into(),
                ));
            }
        }
    }
    let protected_secret_files = secret_store
        .as_ref()
        .map(|store| store.protected_paths())
        .unwrap_or_default();
    let config = Arc::new(config);
    let assembly_progress = config.database_path.as_deref().map(|database| {
        Arc::new(storage::AssemblyProgress::new(
            database,
            tokio::runtime::Handle::current(),
        ))
    });
    let root = Ctx::root_with_sink(
        tokio::runtime::Handle::current(),
        Arc::new(|error| tracing::error!(%error, "App Server runtime error")),
    );
    #[cfg(feature = "testing")]
    let mut progress = match &config.testing_startup_clock {
        Some(clock) => StartupProgress::with_testing_clock(&root, config.startup_timeout, clock)?,
        None => StartupProgress::new(&root, config.startup_timeout)?,
    };
    #[cfg(not(feature = "testing"))]
    let mut progress = StartupProgress::new(&root, config.startup_timeout)?;
    let startup_progress = progress.external();
    let credential_variables = config
        .model_catalog
        .as_ref()
        .map(|models| models.api_key_envs())
        .unwrap_or_default();
    root.provide(dim_agent_capabilities::host::CredentialVariables::new(
        Arc::new(move || credential_variables.clone()),
    ))
    .map_err(|error| ServerError::Runtime(error.into()))?;
    #[cfg(feature = "testing")]
    let image_decode_budget = config.image_decode_budget.clone().unwrap_or_default();
    #[cfg(not(feature = "testing"))]
    let image_decode_budget =
        Arc::new(dim_agent_capabilities::file_storage::images::ImageDecodeBudget::default());
    root.provide_as::<dim_agent_capabilities::file_storage::images::ImageDecodeBudget>(
        image_decode_budget,
    )
    .map_err(|error| ServerError::Runtime(error.into()))?;
    let control = {
        #[cfg(feature = "testing")]
        match &config.publication_hold {
            Some(hold) => ServerControlPlugin::with_shutdown(hold.shutdown.clone()),
            None => ServerControlPlugin::new(),
        }
        #[cfg(not(feature = "testing"))]
        ServerControlPlugin::new()
    };
    let handle = control.0.clone();
    let mut startup = Startup {
        root: root.clone(),
        control: handle.clone(),
        armed: true,
    };
    root.provide(rutis_bridge::LocalId(peer.clone()))
        .map_err(|error| ServerError::Runtime(error.into()))?;
    let sessions_service_view = root.plugin(rutis_bridge::Session::service());
    root.provide(methods::reserved_for_sessions())
        .map_err(|error| ServerError::Runtime(error.into()))?;
    let mut builtins = Modules::new();
    if let Some(code_mode) = config.code_mode.clone() {
        dim_codemode::install_with_config(&mut builder, code_mode);
    }
    dim_agent_capabilities::register_names(&mut builder);
    register_names(builder.catalog_mut());
    crate::plugin_manager::session_typescript::share_names(builder.catalog_mut());
    register_faces(&mut builder);
    builder
        .catalog_mut()
        .register_shared(dim_agent_runtime::names::name_of::<
            dim_agent_capabilities::methods::ReservedMethods,
        >());
    let go_resolver = connection::links::go_resolver(&go_dirs, builder.catalog());
    let go_runtimes =
        rutis_loader::runtime::binary::BinaryRuntimes::<rutis_loader::runtime::go::Go>::new(
            go_resolver.clone(),
            go_project_dir,
            connection::links::go_spawner(),
        );
    let go_runtimes_handle = go_runtimes.handle();
    let mut rows = vec![register_part(
        &mut builtins,
        builder.catalog(),
        move |_| Ok(Box::new(control.clone())),
    )?];
    let native_home = execution_root.filter(|_| config.database_path.is_some());
    let mut files =
        dim_agent_capabilities::file_storage::FileStoragePlugin::new(config.file_roots.clone());
    if let Some(boundary) = &config.workspace_boundary {
        let mut boundary = boundary.clone();
        if execution_root.is_some() {
            let home = config.platform_home.as_ref().unwrap_or(&boundary.home);
            if home.is_absolute() {
                let dim_dir = home.join(".dim");
                for dir in [dim_dir.join("exec"), dim_dir.join("session-files")] {
                    if !boundary.read_only_roots.contains(&dir) {
                        boundary.read_only_roots.push(dir);
                    }
                }
            }
        }
        files = files
            .resolution_home(boundary.home.clone())
            .workspace_boundary(boundary);
    } else if let Some(home) = &config.platform_home {
        files = files.resolution_home(home.clone());
    }
    if execution_root.is_some() {
        files = files.with_mount_target(dim_agent_capabilities::environment::MountTarget::Local);
    }
    rows.push(register_part(
        &mut builtins,
        builder.catalog(),
        move |_| Ok(Box::new(files.clone())),
    )?);
    let identity = dim_agent_aimux::ModelIdentity::new(config.user_agent.clone());
    let model_recording = dim_agent_aimux::ModelRequestRecording::default();
    if config.model_catalog.is_some() || product_root.is_some() {
        let has_files = config.database_path.is_some();
        let plugin_identity = identity.clone();
        let plugin_recording = model_recording.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                let plugin = if has_files {
                    dim_agent_aimux::AimuxPlugin::with_files(names.key()?)
                } else {
                    dim_agent_aimux::AimuxPlugin::default()
                };
                Ok(Box::new(
                    plugin
                        .with_identity(plugin_identity.clone())
                        .with_recording(plugin_recording.clone()),
                ))
            },
        )?);
    }
    if let Some(models) = &config.model_catalog {
        dim_agent_aimux::register_names(&mut builder);
        let models = models.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |_| {
                Ok(Box::new(dim_agent_aimux::ConfiguredModelsPlugin(
                    models.clone(),
                )))
            },
        )?);
    }
    if let (Some(path), Some(files_root)) = (&config.database_path, session_files_root) {
        let postgres = match &config.session_postgres_url_file {
            Some(file) => Some(storage::PostgresStorage::prepare_url_file(file).await?),
            None => None,
        };
        let session_postgres = postgres.clone();
        let path = path.clone();
        let assembly_progress = assembly_progress.clone();
        let startup_progress = startup_progress.clone();
        let output_root = config.output_root.clone();
        let offline_migration = config.offline_migration;
        #[cfg(feature = "testing")]
        let migration_fault = config.testing_migration_fault;
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |_| {
                let plugin = match &output_root {
                    Some(output_root) => storage::SqliteStoragePlugin::new(path.clone())
                        .with_output_root(output_root.clone()),
                    None => storage::SqliteStoragePlugin::new(path.clone()),
                };
                let plugin = plugin.with_offline_migration(offline_migration);
                #[cfg(feature = "testing")]
                let plugin = plugin.with_testing_migration_fault(migration_fault);
                let plugin = match &session_postgres {
                    Some(pg) => plugin.with_session_postgres_store(pg.clone()),
                    None => plugin,
                };
                let plugin = match &assembly_progress {
                    Some(assembly_progress) => {
                        plugin.with_assembly_progress(assembly_progress.clone())
                    }
                    None => plugin,
                };
                Ok(Box::new(
                    plugin.with_startup_progress(startup_progress.clone()),
                ))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(methods::storage::StorageMethodsPlugin::new(
                names,
            )?))
        })?);
        let blob_store = configured_blob_store.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                let mut plugin = storage::SessionStorePlugin::new(names, files_root)?;
                plugin.postgres = postgres.clone();
                plugin.blob_store = blob_store.clone();
                Ok(Box::new(plugin))
            },
        )?);
        if config.session_execution {
            builder.require_part(agents::threads::SESSION_PART);
            rows.push(register_part(&mut builtins, builder.catalog(), |names| {
                Ok(Box::new(agents::threads::ThreadsPlugin::new(names)?))
            })?);
        }
    }
    if let Some(home) = config
        .product_home
        .clone()
        .filter(|_| config.database_path.is_some())
    {
        #[cfg(feature = "testing")]
        let probe = config.assembly_probe.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                let plugin =
                    environment::worktrees::ManagedWorktreesPlugin::new(names, home.clone())?;
                #[cfg(feature = "testing")]
                let plugin = plugin.with_probe(probe.clone());
                Ok(Box::new(plugin))
            },
        )?);
    }
    rows.push(register_part(&mut builtins, builder.catalog(), |names| {
        Ok(Box::new(methods::ManagementMethodsPlugin::new(names)?))
    })?);
    rows.push(register_part(&mut builtins, builder.catalog(), |names| {
        Ok(Box::new(environment::ExecutionEnvironmentsPlugin::new(
            names,
        )?))
    })?);
    {
        let storage_path = links_storage_path.clone();
        let go_plugin_dirs = go_dirs.clone();
        let initial_rows = initial_link_rows.clone();
        let go_runtimes = Some(go_runtimes_handle.clone());
        let local_peer = peer.clone();
        let bridge_config = bridge_config.clone();
        let bridge_storage_path = bridge_storage_path.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(connection::links::LinksPlugin::new(
                    names,
                    storage_path.clone(),
                    go_plugin_dirs.clone(),
                    initial_rows.clone(),
                    go_runtimes.clone(),
                    local_peer.clone(),
                    bridge_config.clone(),
                    bridge_storage_path.clone(),
                )?))
            },
        )?);
    }
    {
        let can_expose = execution_root.is_some();
        let exposed_roots: Vec<String> = config
            .file_roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let server_endpoint = config
            .unix_path
            .clone()
            .or_else(|| config.pipe_name.as_ref().map(PathBuf::from));
        let exposure_storage_path = plugin_home
            .as_ref()
            .map(|home| environment::shared::default_exposure_file(home));
        let sharing_home = config.target_home.clone().or_else(|| plugin_home.clone());
        let sharing_helper = config.sharing_helper.clone();
        let cli_override = expose_target.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    environment::shared::SharedEnvironmentsPlugin::new(
                        names,
                        can_expose,
                        exposed_roots.clone(),
                        server_endpoint.clone(),
                        exposure_storage_path.clone(),
                        sharing_home.clone(),
                        sharing_helper.clone(),
                        cli_override.clone(),
                    )?,
                ))
            },
        )?);
    }
    if builder.requires_part("WorkspaceTools") {
        let projects = execution_root.or(product_root).is_some();
        let workspace_platform_home = config.platform_home.clone();
        let workspace_boundary = config.workspace_boundary.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    environment::workspace_files::WorkspaceFilesPlugin::new(names, projects)?
                        .with_platform_home(workspace_platform_home.clone())
                        .with_workspace_boundary(workspace_boundary.clone()),
                ))
            },
        )?);
    }
    rows.push(register_part(&mut builtins, builder.catalog(), |_| {
        Ok(Box::new(connection::CallChannelPlugin))
    })?);
    let host_account_methods = product_root.is_some();
    rows.push(register_part(
        &mut builtins,
        builder.catalog(),
        move |names| {
            let account = if host_account_methods {
                Some(names.key::<methods::ManagementMethods>()?)
            } else {
                None
            };
            let owner = provider::managed_provider::ManagedProvidersPlugin::new(account);
            let owner = match product_root {
                Some(root) => owner.with_native_accounts(names.key()?, root),
                None => owner,
            };
            Ok(Box::new(owner))
        },
    )?);
    if let Some(home_root) = plugin_root {
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    dim_agent_capabilities::file_storage::plugin_files::PluginFilesPlugin::new(
                        names, home_root,
                    )?,
                ))
            },
        )?);
    }
    if let Some(home_root) = product_root {
        if let Some(provider) = &config.managed_provider {
            rows.push((provider.0)(&mut builtins, home_root));
            rows.push(register_part(&mut builtins, builder.catalog(), |_| {
                Ok(Box::new(provider::managed_provider::ManagedProviderBinding))
            })?);
        }
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    provider::codex_oauth::OpenAICodexOAuthPlugin::new(names, home_root)?,
                ))
            },
        )?);
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(provider::grok_oauth::GrokOAuthPlugin::new(
                    names, home_root,
                )?))
            },
        )?);
        if let Some(store) = &secret_store {
            let store = store.clone();
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |names| {
                    Ok(Box::new(provider::ProviderSecretHostPlugin::new(
                        names,
                        store.clone(),
                    )?))
                },
            )?);
        }
        let routes = config.provider_routes.clone();
        let adoption = config.provider_adoption.clone();
        let has_secret_host = secret_store.is_some();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(provider::ProviderPlugin::with_session_lifecycle(
                    names,
                    routes.clone(),
                    adoption.clone(),
                    has_secret_host,
                )?))
            },
        )?);
    }
    if let Some(home_root) = execution_root.or(product_root) {
        let build = rutis_loader::resolve::Build::default();
        let names = dim_agent_runtime::Names::copy(builder.catalog(), &build);
        let settings = if native_home.is_some() {
            settings::SettingsPlugin::native(&names, home_root, vec![])
        } else {
            settings::SettingsPlugin::new(&names, home_root, vec![])
        }
        .map_err(|error| ServerError::Configuration(error.to_string()))?;
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |_| Ok(Box::new(settings.clone())),
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(methods::settings::SettingsMethodsPlugin::new(
                names,
            )?))
        })?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                environment::sandbox_settings::SandboxSettingsPlugin::new(names)?,
            ))
        })?);
        let endpoint_cache = config.file_roots[home_root].join("cache").join("endpoints");
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(environment::e2b::E2bEnvironmentsPlugin::new(
                    names,
                    endpoint_cache.clone(),
                )?))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(web::WebPlugin::new(names)?))
        })?);
        if config.model_catalog.is_some() || product_root.is_some() {
            let settings_identity = identity.clone();
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |names| {
                    Ok(Box::new(provider::settings::ProviderSettingsPlugin::new(
                        names,
                        settings_identity.clone(),
                    )?))
                },
            )?);
            let log_recording = model_recording.clone();
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |names| {
                    Ok(Box::new(
                        provider::model_log::ModelLogPlugin::new(names, home_root)?
                            .with_recording(log_recording.clone()),
                    ))
                },
            )?);
        }
    }
    if let Some(home_root) = execution_root {
        let platform_home = config.platform_home.clone();
        let product_home = config.product_home.clone();
        mcp::install(&mut builder);
        builder.require_part(dim_agent_capabilities::agent_loop::execution_prompt::BRANCH_PART);
        if native_home.is_some() {
            dim_agent_attachments::install(&mut builder);
        }
        rows.push(mcp::McpPublication::register_with_policy(
            &mut builtins,
            builder.catalog(),
            mcp::McpStdioPolicy {
                disable_local_stdio: config.mcp_disable_local_stdio,
            },
        )?);
        let mcp_platform_home = platform_home.clone();
        let mcp_max_inline_text_bytes = config.mcp_max_inline_text_bytes;
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    mcp::McpPlugin::new(names, home_root)?
                        .with_platform_home(mcp_platform_home.clone())
                        .with_max_inline_text_bytes(mcp_max_inline_text_bytes),
                ))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                environment::execution_settings::ExecutionSettingsPlugin::new(names)?,
            ))
        })?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                plugin_manager::runtime_manager::ToolchainSourcePlugin::new(names)?,
            ))
        })?);
        dim_agent_runtime::names::register::<
            dim_agent_capabilities::agent_loop::prompt_suggestion::PromptSuggestionSettings,
        >(builder.catalog_mut(), None);
        builder
            .catalog_mut()
            .register_shared(dim_agent_runtime::names::name_of::<
                dim_agent_capabilities::agent_loop::prompt_suggestion::PromptSuggestionSettings,
            >());
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                agents::prompt_suggestion_settings::PromptSuggestionSettingsPlugin::new(names)?,
            ))
        })?);
        {
            let cell = config.compaction_settings.clone();
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |names| {
                    Ok(Box::new(
                        agents::compaction_settings::CompactionSettingsPlugin::new(
                            names,
                            cell.clone(),
                        )?,
                    ))
                },
            )?);
        }
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                agents::prompt_settings::PromptSettingsPlugin::new(names)?,
            ))
        })?);
        let strict_boundary = config.workspace_boundary.is_some();
        let child_home = config.workspace_boundary.as_ref().map(|boundary| {
            std::fs::canonicalize(&boundary.home).unwrap_or_else(|_| boundary.home.clone())
        });
        let protected_files = protected_secret_files.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    dim_agent_capabilities::host_platform::HostPlatformPlugin::new(
                        names,
                        dim_agent_capabilities::host_platform::HostPlatformConfig {
                            execution: names.key()?,
                            toolchain: names.key()?,
                            exec_shell_file: Some((home_root, "exec-shell.json".into())),
                            home: platform_home.clone(),
                        },
                    )?
                    .with_product_home(product_home.clone())
                    .with_child_home(child_home.clone())
                    .with_protected_files(protected_files.clone())
                    .with_strict_boundary(strict_boundary),
                ))
            },
        )?);
        let local_roots: Vec<String> = config
            .file_roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(environment::LocalEnvironmentPlugin::new(
                    names,
                    local_roots.clone(),
                )?))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                environment::exec_shell_settings::ExecShellSettingsPlugin::new(names)?,
            ))
        })?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                environment::execution_settings::ExecutionBackendPlugin::new(names)?,
            ))
        })?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                plugin_manager::skills_management::SkillsCatalogPlugin::new(names)?,
            ))
        })?);
        let has_store = config.database_path.is_some();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    permissions::rules::PermissionRulesPlugin::with_workspace_grants(
                        names, has_store,
                    )?,
                ))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(permissions::auto_review::AutoReviewPlugin::new(
                names,
            )?))
        })?);
        let product_home = config.product_home.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    plugin_manager::hooks_settings::HooksSettingsPlugin::new(
                        names,
                        product_home.clone(),
                    )?,
                ))
            },
        )?);
        rows.push(register_part(&mut builtins, builder.catalog(), |names| {
            Ok(Box::new(
                collaboration::model_policy::CollaborationModelPolicyPlugin::new(names)?,
            ))
        })?);
    }
    let plugins = match &plugin_home {
        Some(home) => Some(
            plugin_manager::State::read(
                home,
                plugin_files.as_deref(),
                config.plugin_defaults.as_deref(),
                &config.plugin_configs,
                builder.catalog_mut(),
            )
            .map_err(ServerError::Configuration)?,
        ),
        None if config.plugin_defaults.is_some() => {
            return Err(ServerError::Configuration(
                "default plugins need a product or target home".into(),
            ));
        }
        None => None,
    };
    if let Some(home) = plugin_home {
        let configuration = ui::extensions::Configuration::new(home.join("ui-cache"));
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(ui::extensions::UiExtensionsPlugin::new(
                    names,
                    configuration.clone(),
                )?))
            },
        )?);
    }
    let plugin_content = match &plugins {
        Some(state) => {
            let build = rutis_loader::resolve::Build::default();
            let names = dim_agent_runtime::Names::copy(builder.catalog(), &build);
            let owners = plugin_manager::Owners::new(root.clone(), &names, state.refusals.clone())
                .map_err(|error| ServerError::Configuration(error.to_string()))?;
            Some((state.clone(), owners))
        }
        None => None,
    };
    let session_parts = config
        .session_typescript
        .as_ref()
        .map(|parts| plugin_manager::session_typescript::Parts::new(parts, &mut builder))
        .transpose()?;
    if let Some(state) = &plugins {
        let state = state.clone();
        let plugin_tools = config.plugin_tools;
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(plugin_manager::PluginManagerPlugin::new(
                    names,
                    state.clone(),
                    plugin_tools,
                )?))
            },
        )?);
    }
    let acquire = config
        .session_typescript
        .as_ref()
        .and_then(|parts| parts.acquire.clone());
    let mut optional = Vec::new();
    if let Some(parts) = &session_parts {
        if let Some(runtimes) = &acquire {
            let python = parts.python.as_ref().ok_or_else(|| {
                ServerError::Configuration("RuntimeManager needs the Python runtime".into())
            })?;
            if let Some(project) = config
                .session_typescript
                .as_ref()
                .and_then(|parts| parts.python.as_ref())
                .map(|python| &python.project)
            {
                std::fs::create_dir_all(project)?;
            }
            let (runtimes, node, python) = (runtimes.clone(), parts.node.clone(), python.clone());
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |names| {
                    Ok(Box::new(
                        plugin_manager::runtime_manager::RuntimeManagerPlugin::new(
                            names,
                            runtimes.clone(),
                            node.clone(),
                            python.clone(),
                        )?,
                    ))
                },
            )?);
        }
        for foreign in parts.runtimes() {
            if acquire.is_some() {
                optional.push(foreign.row);
            } else {
                root.provide_at(foreign.command.clone(), foreign.launch.clone())
                    .map_err(|error| ServerError::Runtime(error.into()))?;
            }
            let runtime = foreign.clone();
            rows.push(register_part(
                &mut builtins,
                builder.catalog(),
                move |_| Ok(Box::new(runtime.connection())),
            )?);
        }
    }
    agents::register(&mut builtins);
    rows.push(register_part(&mut builtins, builder.catalog(), |_| {
        Ok(Box::new(agents::AgentDirectoryPlugin))
    })?);
    rows.push(register_part(&mut builtins, builder.catalog(), |_| {
        Ok(Box::new(collaboration::CollaborationDirectoryPlugin))
    })?);
    builder.exclude_part(agents::external_agents::EXTERNAL_PROXY_BRANCH_PART);
    rows.push(register_part(
        &mut builtins,
        builder.catalog(),
        move |names| {
            Ok(Box::new(
                agents::external_agents::ExternalTurnSinkPlugin::new(names)?,
            ))
        },
    )?);
    {
        let (assembly, config, root) = (builder.clone(), config.clone(), root.clone());
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(AgentsPlugin::new(
                    names,
                    assembly.clone(),
                    config.clone(),
                    root.clone(),
                )?))
            },
        )?);
    }
    {
        let root = root.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(
                    agents::external_agents::ExternalAgentsSupervisorPlugin::new(
                        names,
                        root.clone(),
                    )?,
                ))
            },
        )?);
    }
    {
        let local_execution = config.local_execution();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| Ok(Box::new(CollaborationPlugin::new(names, local_execution)?)),
        )?);
    }
    rows.push(register_part(&mut builtins, builder.catalog(), |names| {
        Ok(Box::new(
            collaboration::remote::RemoteCollaborationMembersPlugin::new(names)?,
        ))
    })?);
    rows.push(register_part(&mut builtins, builder.catalog(), |_| {
        Ok(Box::new(ui::leaf::UiHostPlugin))
    })?);
    {
        let config = config.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| Ok(Box::new(ConnectionPlugin::new(names, config.clone())?)),
        )?);
    }
    {
        let config = config.clone();
        let root = root.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| {
                Ok(Box::new(RpcPlugin::new(
                    names,
                    config.clone(),
                    root.clone(),
                )?))
            },
        )?);
    }
    {
        let config = config.clone();
        rows.push(register_part(
            &mut builtins,
            builder.catalog(),
            move |names| Ok(Box::new(TransportPlugin::new(names, config.clone())?)),
        )?);
    }
    let optional_plugins = match builder.plugin_rows(&mut builtins).await {
        Ok(plugins) => {
            rows.extend(
                plugins
                    .rows
                    .iter()
                    .map(|row| row["id"].as_str().expect("plugin row id").to_owned()),
            );
            plugins.optional
        }
        Err(error) => {
            startup.armed = false;
            crate::connection::control::request_shutdown(&handle, false);
            return Err(match root.shutdown().await {
                Ok(()) => error,
                Err(cleanup) => error.with_cleanup(cleanup.into()),
            }
            .into());
        }
    };
    let reserved_names = session_parts
        .iter()
        .flat_map(|parts| &parts.rows)
        .flat_map(|row| [&row["id"], &row["name"]])
        .filter_map(serde_json::Value::as_str);
    let session_row = match builder.install(&mut builtins, reserved_names).await {
        Ok(row) => row,
        Err(error) => {
            startup.armed = false;
            crate::connection::control::request_shutdown(&handle, false);
            return Err(match root.shutdown().await {
                Ok(()) => error,
                Err(cleanup) => error.with_cleanup(cleanup.into()),
            }
            .into());
        }
    };
    let mut rows: Vec<_> = rows
        .iter()
        .map(|name| serde_json::json!({ "id": name, "name": name }))
        .collect();
    rows.push(agents::group_row(&builder, session_row));
    let mut required: Vec<String> = rows
        .iter()
        .map(|row| row["id"].as_str().expect("host row id").to_owned())
        .filter(|id| !optional.contains(&id.as_str()) && !optional_plugins.contains(id))
        .collect();
    if let Some(parts) = &session_parts {
        for row in &parts.rows {
            if rows
                .iter()
                .any(|host| row["id"] == host["id"] || row["name"] == host["name"])
            {
                return Err(ServerError::Configuration(
                    "TypeScript row collides with a host row".into(),
                ));
            }
        }
        rows.extend(parts.rows.clone());
    }
    let runtime_rows = session_parts
        .iter()
        .filter(|_| acquire.is_none())
        .flat_map(|parts| parts.runtimes())
        .map(|foreign| RuntimeRow {
            row: foreign.row,
            key: SessionRows::key(foreign.row),
        })
        .collect();
    let plugin_layer = match &plugins {
        Some(state) => {
            let builtins = rows
                .iter()
                .filter(|row| row.get("group").is_none())
                .map(|row| row["id"].as_str().expect("host row id").to_owned())
                .filter(|id| required.contains(id) || optional_plugins.contains(id))
                .collect();
            let layer = state
                .layer(builtins, builder.catalog().clone())
                .map_err(ServerError::Configuration)?;
            required.retain(|row| !layer.off.contains(row));
            required.extend(layer.locked);
            Some(rutis_loader::Layer::new(
                plugin_manager::LAYER,
                layer.patches,
            ))
        }
        None => None,
    };
    let sessions = session_parts.map(|parts| {
        let (sessions, snapshots) = parts.resolver(builder.catalog());
        let rows: Vec<_> = parts.runtimes().map(|foreign| foreign.row).collect();
        (sessions, snapshots, rows)
    });
    let binary_sessions = (sessions.is_none() && plugins.is_some())
        .then(|| plugin_manager::session_typescript::BinarySessionResolver::new(builder.catalog()));
    let mut resolver = rutis_loader::Chain::new()
        .with(builtins)
        .with_shared(go_resolver);
    if sessions.is_some() {
        resolver = resolver.with(plugin_manager::session_typescript::IsolatedNodeResolver);
    }
    if plugins.is_some() {
        resolver = resolver.with(plugin_manager::session_typescript::BinaryPluginResolver);
    }
    if let Some((_, snapshots, _)) = &sessions {
        resolver = resolver.with_shared(snapshots.clone());
    } else if let Some(binary_sessions) = &binary_sessions {
        resolver = resolver.with(binary_sessions.clone());
    }
    let plugin = rutis_loader::LoaderPlugin::new(
        resolver,
        rutis_loader::LoaderOptions {
            catalog: builder.catalog().clone(),
            ..Default::default()
        },
    );
    let loader = plugin.handle();
    if let Some((sessions, _, _)) = &sessions {
        sessions.attach(&loader);
    } else if let Some(binary_sessions) = &binary_sessions {
        binary_sessions.attach(&loader);
    }
    let loader_view = root.plugin(plugin);
    let go_runtimes_view = root.plugin(go_runtimes);
    let processes = Processes {
        loader,
        view: loader_view,
        runtime_rows,
        required,
    };
    let assembly = rutis_loader::Layer::new(
        "assembly",
        vec![rutis_loader::Patch {
            insert: Some(rows),
            ..Default::default()
        }],
    );
    if let Some(assembly_progress) = &assembly_progress {
        let assembly_progress = assembly_progress.clone();
        progress.on_progress(move || assembly_progress.progress());
    }
    let started = progress
        .wait(
            async {
                wait_active(
                    &root,
                    &[
                        sessions_service_view.clone(),
                        processes.view.clone(),
                        go_runtimes_view.clone(),
                    ],
                    config.startup_timeout,
                    &CancellationToken::new(),
                )
                .await?;
                if let Some((sessions, _, rows)) = &sessions {
                    for row in rows {
                        sessions.follow_row(row);
                    }
                }
                let layers = std::iter::once(assembly.clone())
                    .chain(plugin_layer.clone())
                    .chain(std::iter::once(connection::links::links_layer(
                        &initial_link_rows,
                    )))
                    .collect();
                let report = processes
                    .loader
                    .reconcile(layers, None)
                    .await
                    .map_err(|error| AgentError::Build(error.to_string()))?;
                let failures: Vec<_> = report
                    .failures
                    .iter()
                    .filter(|failure| processes.required.contains(&failure.id))
                    .collect();
                if !failures.is_empty() || !report.issues.is_empty() {
                    return Err(AgentError::Build(format!(
                        "process assembly: {:?} {:?}",
                        failures, report.issues
                    )));
                }
                processes.ready(&root).await
            },
            || processes.roots(),
        )
        .await;
    let started = match started {
        Some(result) => result,
        None => Err(processes.timed_out(&root).await),
    };
    if let Err(error) = started {
        if let Some(assembly_progress) = &assembly_progress {
            assembly_progress.stop();
        }
        tracing::error!(%error, "App Server startup failed before cleanup");
        for plugin in root.diagnostics().plugins {
            if plugin.state != rutis::host::FiberState::Active {
                let unmet: Vec<_> = plugin
                    .injects
                    .iter()
                    .filter(|dependency| {
                        dependency.status != rutis::host::diagnostics::DependencyStatus::Ready
                    })
                    .map(|dependency| {
                        format!("{} {:?}", dependency.key.describe(), dependency.status)
                    })
                    .collect();
                tracing::error!(
                    plugin = %plugin.name,
                    state = ?plugin.state,
                    ?unmet,
                    "App Server inactive startup row"
                );
            }
        }
        startup.armed = false;
        crate::connection::control::request_shutdown(&handle, false);
        let cleanup = root.shutdown().await;
        return Err(match cleanup {
            Ok(()) => error,
            Err(cleanup) => error.with_cleanup(cleanup.into()),
        }
        .into());
    }
    if let Some((state, owners)) = &plugin_content {
        state.startup_content(owners).await;
    }
    let addresses = root
        .get::<ListenAddresses>()
        .ok_or_else(|| ServerError::Configuration("listener addresses missing".into()))?
        .read()
        .map_err(|error| ServerError::Configuration(error.to_string()))?;
    let websocket_address = match &addresses.websocket_address {
        Some(address) => Some(address.parse().map_err(|error| {
            ServerError::Configuration(format!("bound websocket address: {error}"))
        })?),
        None => None,
    };
    #[cfg(feature = "testing")]
    if let Some(hold) = &config.publication_hold {
        hold.wait().await;
    }
    if let Some(assembly_progress) = &assembly_progress {
        assembly_progress.finish();
    }
    crate::connection::control::open(&handle);
    let task = tokio::spawn(coordinate(root.clone(), handle.clone()));
    startup.armed = false;
    Ok(RunningServer {
        unix_path: addresses.unix_path.map(PathBuf::from),
        pipe_name: addresses.pipe_name,
        websocket_address,
        root,
        config,
        processes,
        control: handle,
        task: Some(task),
    })
}

pub(crate) fn register_names(catalog: &mut dim_agent_runtime::names::ServiceCatalog) {
    use dim_agent_runtime::{SESSION_GROUP, names::register};
    register::<storage::SqliteStorage>(catalog, None);
    register::<storage::SessionStore>(catalog, None);
    catalog.register_shared("store");
    register::<environment::worktrees::ManagedWorktrees>(catalog, None);
    catalog.register_shared("managedWorktrees");
    register::<AgentIndex>(catalog, None);
    register::<rutis_loader::Loader>(catalog, None);
    register::<ConnectionHub>(catalog, None);
    register::<mcp::ElicitationResponders>(catalog, None);
    catalog.register_shared(dim_agent_runtime::names::name_of::<ListenAddresses>());
    register::<ui::host::UiHost>(catalog, None);
    register::<ui::extensions::UiExtensions>(catalog, None);
    catalog.register_shared(dim_agent_runtime::names::name_of::<
        ui::extensions::UiExtensions,
    >());
    register::<ui::extensions::UiResources>(catalog, Some(SESSION_GROUP));
    register::<dyn provider::managed_provider::ManagedProvider>(catalog, None);
    register::<provider::codex_oauth::OpenAICodexOAuthService>(catalog, None);
    register::<provider::grok_oauth::GrokOAuthService>(catalog, None);
    register::<provider::account::DimAccount>(catalog, None);
    catalog.register_shared("dimAccount");
    register::<provider::ProviderSecretHost>(catalog, None);
    register::<mcp::McpService>(catalog, None);
    catalog.register_shared("mcpService");
    register::<plugin_manager::hooks_settings::HooksService>(catalog, None);
    catalog.register_shared("hooksService");
    register::<environment::ExecutionEnvironments>(catalog, None);
    register::<environment::EnvironmentWake>(catalog, None);
    catalog.register_shared(dim_agent_capabilities::environment::SERVICE_ENVIRONMENT_WAKE);
    register::<agents::external_agents::ExternalTurnRegistry>(catalog, None);
    register::<agents::external_agents::ExternalTurnSink>(catalog, None);
    catalog.register_shared(
        dim_agent_capabilities::agent_loop::external_agent::SERVICE_EXTERNAL_TURN_SINK,
    );
    register::<environment::sandbox_settings::SandboxSettings>(catalog, None);
    register::<environment::e2b::E2bEnvironments>(catalog, None);
    register::<plugin_manager::runtime_manager::RuntimeService>(catalog, None);
    register::<collaboration::CollaborationMembers>(catalog, None);
    catalog.register_shared(collaboration::SERVICE_COLLABORATION_MEMBERS);
    register::<collaboration::CollaborationSession>(catalog, Some(SESSION_GROUP));
    catalog.register_shared_instance("collaborationSession", SESSION_GROUP);
    register::<mcp::McpSession>(catalog, Some(SESSION_GROUP));
    register::<dim_agent_capabilities::file_storage::plugin_files::PluginFiles>(catalog, None);
    register::<dim_agent_capabilities::file_storage::plugin_records::PluginRecords>(catalog, None);
    catalog.register_shared(dim_agent_runtime::names::name_of::<CallChannel>());
    for name in [
        "pluginFiles",
        "pluginRecords",
        "processActivity",
        "sessions",
        "sessionFiles",
        "settings",
        "ocrHelper",
        connection::links::RUTIS_SESSIONS_SERVICE,
    ] {
        catalog.register_shared(name);
    }
}

pub fn register_faces(builder: &mut dim_agent_runtime::AgentBuilder) {
    for (name, reason) in [
        ("agentIndex", "owner-api"),
        ("compactionStrategyHost", "hot-path"),
        ("configurationPublisher", "hot-path"),
        ("connectionHub", "control"),
        ("contextModelHost", "hot-path"),
        ("contextPreparationOwner", "owner-api"),
        ("contextUsage", "hot-path"),
        ("e2bEnvironments", "owner-api"),
        ("elicitationResponders", "control"),
        ("executionEnvironments", "owner-api"),
        ("externalTurnRegistry", "owner-api"),
        ("fileReads", "hot-path"),
        ("grokOAuthService", "secret"),
        ("historyRenderer", "hot-path"),
        ("loader", "owner-api"),
        ("mentionIndex", "host-resource"),
        ("modelHost", "owner-api"),
        ("openAICodexOAuthService", "secret"),
        ("prepareContextHost", "hot-path"),
        ("prepareModelHost", "hot-path"),
        ("providerConnectionResolver", "host-resource"),
        ("sandboxSettings", "secret"),
        ("sessionGrantStore", "owner-api"),
        ("sessionStore", "owner-api"),
        ("timelineFactory", "control"),
        ("toolBinding", "hot-path"),
        ("toolExecutor", "hot-path"),
        ("toolLive", "hot-path"),
        ("uiHost", "control"),
    ] {
        builder.internal_name(name, reason);
    }
    builder.internal_name(
        &dim_agent_runtime::names::name_of::<storage::SqliteStorage>(),
        "owner-api",
    );
}

pub fn catalog() -> dim_agent_runtime::names::ServiceCatalog {
    let mut catalog = dim_agent_capabilities::catalog();
    register_names(&mut catalog);
    catalog
}

pub(crate) fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(path)
}

async fn coordinate(root: Ctx, control: Arc<ProcessActivity>) -> Result<ShutdownReason> {
    crate::connection::control::shutdown_requested(&control).await;
    let hub = root.get::<ConnectionHub>();
    let rpc = hub.as_ref().and_then(|hub| hub.take_rpc());
    let replies = hub.as_ref().map(|hub| hub.replies.clone());
    if let Some(hub) = &hub {
        hub.shutdown_requests.close();
        hub.shutdown_requests.wait().await;
    }
    if crate::connection::control::forced(&control) {
        if let Some(hub) = hub {
            hub.close().await;
        }
        crate::connection::control::settle_shutdown(&control, false);
        if let Some(replies) = replies {
            replies.close();
            replies.wait().await;
        }
        return Ok(ShutdownReason::Forced);
    }
    let environments = root.get::<environment::ExecutionEnvironments>();
    let mut errors = vec![];
    if let Some(providers) = root.get_at(&provider::managed_provider::owner_key()) {
        providers.quiesce().await;
    }
    if let Some(index) = root.get::<AgentIndex>() {
        for error in index.settle_all().await {
            errors.push(error);
        }
    }
    if let Some(rpc) = rpc {
        rpc.unloading.cancel();
        rpc.commands.close();
        rpc.commands.wait().await;
    }
    if let Some(hub) = hub {
        hub.close().await;
    }
    if let Err(error) = root.shutdown().await {
        errors.push(error.into());
    }
    if let Some(environments) = environments {
        let unresolved = environments.unresolved_rollbacks();
        if !unresolved.is_empty() {
            errors.push(AgentError::fault(
                "execution_environments.shutdown",
                format!(
                    "unresolved execution environment rollbacks remaining at shutdown: {}",
                    unresolved.join(", ")
                ),
            ));
        }
    }
    let cleanup = AgentError::aggregate(errors);
    let result = if let Some(fault) = crate::connection::control::take_fault(&control) {
        let fault = match fault.code.as_str() {
            "io" => ServerError::Io(std::io::Error::other(fault.message)),
            _ => ServerError::Runtime(AgentError::Build(fault.message)),
        };
        Err(match cleanup {
            Ok(()) => fault,
            Err(cleanup) => ServerError::Cleanup {
                cause: Box::new(fault),
                cleanup,
            },
        })
    } else {
        cleanup
            .map(|()| ShutdownReason::Graceful)
            .map_err(ServerError::from)
    };
    crate::connection::control::settle_shutdown(&control, result.is_ok());
    if let Some(replies) = replies {
        replies.close();
        replies.wait().await;
    }
    result
}
