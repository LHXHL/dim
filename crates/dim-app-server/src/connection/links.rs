pub mod bridge;
mod install;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
pub use dim_endpoint::links::{
    LINK_ROW_ID_PREFIX, LINKS_LAYER, LinkRow, LinksFile, RUTIS_SESSIONS_SERVICE, go_resolver,
    go_spawner, links_layer, read_links_file, validate_link_id, validate_link_rows,
    write_links_file,
};
pub use install::{
    AvailableLinkPluginEntry, DEFAULT_RELEASE_HOST_BASE, LinkInstallReply, OFFICIAL_LINK_PLUGINS,
    OfficialLinkPlugin, RELEASE_BASE_URL_ENV, archive_filename_for_current_host, available_plugins,
    binary_filename, find_installed_binary, lookup_official_plugin,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, Key, TypeKey};
use rutis_loader::Loader;
use rutis_loader::report::{EntryStatus, Failure};
use rutis_loader::runtime::binary::{BinaryRuntimeState, BinaryRuntimesHandle};
use rutis_loader::runtime::go::Go;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::connection::control::ProcessActivity;
use crate::methods::ManagementMethods;
use crate::protocol::Empty;
use bridge::{
    BoundBridgeListener, BridgeConfig, BridgeMux, BridgeMuxError, BridgePolicy, BridgeRejection,
    BridgeStatusReply, ValidatedBridgePolicy, write_bridge_config,
};
use rutis_bridge::PeerId;
use tokio_util::sync::CancellationToken;

const LINKS_RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkStatusEntry {
    pub id: String,
    pub name: String,
    pub config: Value,
    pub enabled: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoRuntimeStatusEntry {
    pub name: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinksListReply {
    pub links: Vec<LinkStatusEntry>,
    pub go_runtimes: Vec<GoRuntimeStatusEntry>,
    pub available_plugins: Vec<AvailableLinkPluginEntry>,
}

fn default_config_object() -> Value {
    Value::Object(Default::default())
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkSetParams {
    id: String,
    name: String,
    #[serde(default = "default_config_object")]
    config: Value,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    auto_install: bool,
    #[serde(default)]
    release_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkInstallParams {
    plugin: String,
    #[serde(default)]
    release_url: Option<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkRemoveParams {
    id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkRemoveReply {
    removed: bool,
    id: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BridgeRejectionsParams {
    #[serde(default)]
    since_seq: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeRejectionsReply {
    pub rejections: Vec<BridgeRejection>,
    pub total: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BridgePeerParams {
    peer_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePeerActionReply {
    pub peer_id: String,
    pub applied: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BridgePolicySetParams {
    policy: BridgePolicy,
}

struct BridgeAdminService {
    mux: Option<Arc<BridgeMux>>,
    listener_config: Option<bridge::BridgeListenerConfig>,
    storage_path: Option<PathBuf>,
    local_peer: PeerId,
    write_lock: Mutex<()>,
}

impl BridgeAdminService {
    fn status(&self) -> BridgeStatusReply {
        match &self.mux {
            Some(mux) => mux.status(),
            None => BridgeStatusReply {
                enabled: false,
                listen_address: None,
                path: None,
                peers: Vec::new(),
                rejection_count: 0,
            },
        }
    }

    fn rejections(&self, params: BridgeRejectionsParams) -> BridgeRejectionsReply {
        match &self.mux {
            Some(mux) => BridgeRejectionsReply {
                rejections: mux.rejections(params.since_seq, params.limit),
                total: mux.audit().count(),
            },
            None => BridgeRejectionsReply {
                rejections: Vec::new(),
                total: 0,
            },
        }
    }

    fn require_mux(&self) -> Result<&Arc<BridgeMux>, RpcError> {
        self.mux.as_ref().ok_or_else(|| {
            RpcError::service(
                "bridge_disabled",
                "multiplexed bridge listener is not enabled on this server",
            )
        })
    }

    async fn disconnect(&self, peer_id: String) -> Result<BridgePeerActionReply, RpcError> {
        let mux = self.require_mux()?;
        let applied = mux
            .disconnect_peer(&peer_id)
            .await
            .map_err(map_bridge_mux_error)?;
        Ok(BridgePeerActionReply { peer_id, applied })
    }

    async fn revoke(&self, peer_id: String) -> Result<BridgePeerActionReply, RpcError> {
        let mux = self.require_mux()?;
        let _guard = self.write_lock.lock().await;
        if let (Some(path), Some(listener)) = (&self.storage_path, &self.listener_config) {
            let mut next_policy = mux.policy_snapshot();
            let Some(peer) = next_policy
                .peers
                .iter_mut()
                .find(|peer| peer.peer_id == peer_id)
            else {
                return Err(RpcError::service(
                    "bridge_peer_not_found",
                    format!("peer {peer_id:?} is not enrolled"),
                ));
            };
            peer.revoked = true;
            write_bridge_config(
                path,
                &BridgeConfig {
                    listener: listener.clone(),
                    policy: next_policy,
                },
            )
            .map_err(|error| RpcError::service("bridge_persist_failed", error.to_string()))?;
        }
        let applied = mux
            .revoke_peer(&peer_id)
            .await
            .map_err(map_bridge_mux_error)?;
        Ok(BridgePeerActionReply { peer_id, applied })
    }

    async fn set_policy(&self, policy: BridgePolicy) -> Result<BridgeStatusReply, RpcError> {
        let mux = self.require_mux()?;
        let _guard = self.write_lock.lock().await;
        ValidatedBridgePolicy::compile(policy.clone(), Some(&self.local_peer))
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        if let (Some(path), Some(listener)) = (&self.storage_path, &self.listener_config) {
            write_bridge_config(
                path,
                &BridgeConfig {
                    listener: listener.clone(),
                    policy: policy.clone(),
                },
            )
            .map_err(|error| RpcError::service("bridge_persist_failed", error.to_string()))?;
        }
        mux.update_policy(policy)
            .await
            .map_err(map_bridge_mux_error)?;
        Ok(mux.status())
    }
}

fn map_bridge_mux_error(error: BridgeMuxError) -> RpcError {
    match error {
        BridgeMuxError::UnknownPeer { .. } => {
            RpcError::service("bridge_peer_not_found", error.to_string())
        }
        BridgeMuxError::Policy(_) => RpcError::invalid(error.to_string()),
        BridgeMuxError::PeerRevoked { .. } | BridgeMuxError::AuthRejected => {
            RpcError::service("bridge_auth_rejected", error.to_string())
        }
        BridgeMuxError::Relay(_) | BridgeMuxError::Closing => {
            RpcError::service("bridge_error", error.to_string())
        }
    }
}

struct LinksService {
    loader: Loader,
    storage_path: Option<PathBuf>,
    go_plugin_dirs: Vec<PathBuf>,
    go_runtimes: Option<BinaryRuntimesHandle<Go>>,
    rows: Mutex<Vec<LinkRow>>,
    install_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl LinksService {
    async fn list(&self) -> LinksListReply {
        let rows = self.rows.lock().await.clone();
        let links = rows.into_iter().map(|row| self.describe(row)).collect();
        let go_runtimes = self
            .go_runtimes
            .as_ref()
            .map(|handle| {
                handle
                    .runtimes()
                    .into_iter()
                    .map(|info| {
                        let (state, error) = match info.state {
                            BinaryRuntimeState::NotStarted => ("idle".to_owned(), None),
                            BinaryRuntimeState::Starting => ("starting".to_owned(), None),
                            BinaryRuntimeState::Running => ("running".to_owned(), None),
                            BinaryRuntimeState::Stopped(reason) => {
                                ("stopped".to_owned(), (!reason.is_empty()).then_some(reason))
                            }
                            _ => ("unknown".to_owned(), None),
                        };
                        GoRuntimeStatusEntry {
                            name: info.name,
                            state,
                            error: error.or_else(|| info.manifest.err()),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let available_plugins = install::available_plugins(&self.go_plugin_dirs);
        LinksListReply {
            links,
            go_runtimes,
            available_plugins,
        }
    }

    async fn install_plugin(
        &self,
        plugin_spec: &str,
        release_url: Option<&str>,
        force: bool,
    ) -> Result<LinkInstallReply, RpcError> {
        let plugin = install::lookup_official_plugin(plugin_spec).ok_or_else(|| {
            let known: Vec<&str> = OFFICIAL_LINK_PLUGINS
                .iter()
                .map(|entry| entry.kind)
                .collect();
            RpcError::invalid(format!(
                "unknown rutis-network link plugin {plugin_spec:?}; supported plugins: {}",
                known.join(", ")
            ))
        })?;
        let install_dir = self.go_plugin_dirs.first().cloned().ok_or_else(|| {
            RpcError::service(
                "links_install_unavailable",
                "no Go plugin directory is configured on this server",
            )
        })?;
        let lock = {
            let mut locks = self.install_locks.lock().await;
            locks
                .entry(plugin.kind.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        let mut reply = install::install_official_plugin(
            &install_dir,
            &self.go_plugin_dirs,
            plugin,
            release_url,
            force,
        )
        .await
        .map_err(|error| RpcError::service("link_install_failed", error))?;
        if !reply.already_installed {
            reply.reload_errors = self.reload_rows_for(plugin, force).await;
        }
        Ok(reply)
    }

    async fn reload_rows_for(&self, plugin: &OfficialLinkPlugin, all_enabled: bool) -> Vec<String> {
        let target_rows: Vec<(String, String)> = {
            let rows = self.rows.lock().await;
            rows.iter()
                .filter(|row| {
                    row.enabled
                        && install::lookup_official_plugin(&row.name)
                            .is_some_and(|matched| matched.kind == plugin.kind)
                })
                .filter_map(|row| {
                    let loader_id = row.loader_row_id();
                    let should_reload = all_enabled
                        || matches!(
                            self.loader.get(&loader_id).map(|info| info.status),
                            Some(EntryStatus::Unresolved(_))
                        );
                    should_reload.then(|| (row.id.clone(), loader_id))
                })
                .collect()
        };
        let mut errors = Vec::new();
        for (row_id, loader_id) in target_rows {
            if let Err(error) = self.loader.reload(&loader_id).await {
                tracing::warn!(
                    link_id = %row_id,
                    plugin = plugin.kind,
                    %error,
                    "failed reloading link row after plugin install"
                );
                errors.push(format!("{row_id}: {error}"));
            }
        }
        errors
    }

    async fn set(&self, request: LinkSetParams) -> Result<LinkStatusEntry, RpcError> {
        let row = LinkRow {
            id: request.id,
            name: request.name,
            config: request.config,
            enabled: request.enabled,
        };
        row.validate().map_err(RpcError::invalid)?;
        let installed_plugin = if row.enabled && request.auto_install {
            match install::lookup_official_plugin(&row.name) {
                Some(plugin)
                    if install::find_installed_binary(&self.go_plugin_dirs, plugin).is_none() =>
                {
                    let installed = self
                        .install_plugin(plugin.kind, request.release_url.as_deref(), false)
                        .await?;
                    (!installed.already_installed).then_some(plugin)
                }
                _ => None,
            }
        } else {
            None
        };
        let mut rows = self.rows.lock().await;
        let previous = rows.clone();
        let mut next = previous.clone();
        match next.iter_mut().find(|existing| existing.id == row.id) {
            Some(existing) => *existing = row.clone(),
            None => next.push(row.clone()),
        }
        let new_failures = self.commit_rows(&previous, &next).await?;
        *rows = next;
        drop(rows);
        let mut reload_error = None;
        if installed_plugin.is_some()
            && matches!(
                self.loader
                    .get(&row.loader_row_id())
                    .map(|info| info.status),
                Some(EntryStatus::Unresolved(_))
            )
            && let Err(error) = self.loader.reload(&row.loader_row_id()).await
        {
            tracing::warn!(
                link_id = %row.id,
                %error,
                "failed reloading link row after auto-install"
            );
            reload_error = Some(error.to_string());
        }
        let loader_id = row.loader_row_id();
        let failure_error = new_failures
            .into_iter()
            .find(|failure| failure.id == loader_id)
            .map(|failure| failure.error);
        let mut entry = self.describe(row);
        if entry.error.is_none() {
            entry.error = reload_error.or(failure_error);
        }
        Ok(entry)
    }

    async fn remove(&self, id: String) -> Result<LinkRemoveReply, RpcError> {
        validate_link_id(&id).map_err(RpcError::invalid)?;
        let mut rows = self.rows.lock().await;
        let previous = rows.clone();
        let Some(index) = previous.iter().position(|existing| existing.id == id) else {
            return Err(RpcError::service(
                "link_not_found",
                format!("link {id:?} is not configured"),
            ));
        };
        let mut next = previous.clone();
        next.remove(index);
        self.commit_rows(&previous, &next).await?;
        *rows = next;
        Ok(LinkRemoveReply { removed: true, id })
    }

    async fn reconcile_rows(&self, rows: &[LinkRow]) -> Result<Vec<Failure>, RpcError> {
        let next = links_layer(rows);
        let mut layers = self.loader.layers();
        match layers.iter_mut().find(|layer| layer.name == LINKS_LAYER) {
            Some(layer) => layer.patches = next.patches,
            None => layers.push(next),
        }
        let report =
            tokio::time::timeout(LINKS_RECONCILE_TIMEOUT, self.loader.reconcile(layers, None))
                .await
                .map_err(|_| {
                    RpcError::service(
                        "links_reconcile_timeout",
                        format!(
                            "reconciling links layer timed out after {}s",
                            LINKS_RECONCILE_TIMEOUT.as_secs()
                        ),
                    )
                })?
                .map_err(|error| RpcError::service("links_reconcile_failed", error.to_string()))?;
        if let Some(issue) = report.issues.first() {
            return Err(RpcError::service("links_invalid", format!("{issue:?}")));
        }
        if let Some(non_link_failure) = report
            .new_failures
            .iter()
            .find(|failure| !failure.id.starts_with(LINK_ROW_ID_PREFIX))
        {
            return Err(RpcError::service(
                "links_reconcile_failed",
                format!(
                    "link change broke host row {}: {}",
                    non_link_failure.id, non_link_failure.error
                ),
            ));
        }
        for failure in &report.new_failures {
            tracing::warn!(
                row = %failure.id,
                error = %failure.error,
                "link row failed during reconcile"
            );
        }
        Ok(report.new_failures)
    }

    async fn commit_rows(
        &self,
        previous: &[LinkRow],
        next: &[LinkRow],
    ) -> Result<Vec<Failure>, RpcError> {
        let new_failures = match self.reconcile_rows(next).await {
            Ok(failures) => failures,
            Err(error) => {
                let _ = self.reconcile_rows(previous).await;
                return Err(error);
            }
        };
        if let Some(path) = &self.storage_path
            && let Err(error) = write_links_file(path, next)
        {
            let _ = self.reconcile_rows(previous).await;
            return Err(RpcError::service("links_persist_failed", error));
        }
        Ok(new_failures)
    }

    fn describe(&self, row: LinkRow) -> LinkStatusEntry {
        if !row.enabled {
            return LinkStatusEntry {
                id: row.id,
                name: row.name,
                config: row.config,
                enabled: false,
                state: "disabled".to_owned(),
                error: None,
            };
        }
        let loader_id = row.loader_row_id();
        let (state, error) = match self.loader.get(&loader_id).map(|info| info.status) {
            Some(EntryStatus::Disabled) => ("disabled".to_owned(), None),
            Some(EntryStatus::Inactive) => ("inactive".to_owned(), None),
            Some(EntryStatus::Stopped) => ("stopped".to_owned(), None),
            Some(EntryStatus::Unresolved(error)) => {
                ("unresolved".to_owned(), Some(error.to_string()))
            }
            Some(EntryStatus::Running(snapshot)) => {
                let state = match snapshot.state {
                    FiberState::Active => "active",
                    FiberState::Loading | FiberState::Pending => "starting",
                    FiberState::Failed => "failed",
                    FiberState::Unloading | FiberState::Disposed => "stopped",
                };
                (
                    state.to_owned(),
                    snapshot.error.map(|error| error.to_string()),
                )
            }
            None => ("inactive".to_owned(), None),
            Some(_) => ("unknown".to_owned(), None),
        };
        LinkStatusEntry {
            id: row.id,
            name: row.name,
            config: row.config,
            enabled: true,
            state,
            error,
        }
    }
}

pub(crate) struct LinksPlugin {
    loader: Key<Loader>,
    methods: Key<ManagementMethods>,
    control: Key<ProcessActivity>,
    storage_path: Option<PathBuf>,
    go_plugin_dirs: Vec<PathBuf>,
    initial_rows: Vec<LinkRow>,
    go_runtimes: Option<BinaryRuntimesHandle<Go>>,
    local_peer: PeerId,
    bridge_config: Option<BridgeConfig>,
    bridge_storage_path: Option<PathBuf>,
}

impl LinksPlugin {
    #[allow(
        clippy::too_many_arguments,
        reason = "plugin wiring carries distinct link and multiplexed bridge configuration inputs"
    )]
    pub(crate) fn new(
        names: &Names<'_>,
        storage_path: Option<PathBuf>,
        go_plugin_dirs: Vec<PathBuf>,
        initial_rows: Vec<LinkRow>,
        go_runtimes: Option<BinaryRuntimesHandle<Go>>,
        local_peer: PeerId,
        bridge_config: Option<BridgeConfig>,
        bridge_storage_path: Option<PathBuf>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            loader: names.key()?,
            methods: names.key()?,
            control: names.key()?,
            storage_path,
            go_plugin_dirs,
            initial_rows,
            go_runtimes,
            local_peer,
            bridge_config,
            bridge_storage_path,
        })
    }
}

impl DynPlugin for LinksPlugin {
    fn name(&self) -> &str {
        "Links"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.loader.erase(),
            self.methods.erase(),
            self.control.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let storage_path = self.storage_path.clone();
        let go_plugin_dirs = self.go_plugin_dirs.clone();
        let initial_rows = self.initial_rows.clone();
        let go_runtimes = self.go_runtimes.clone();
        let local_peer = self.local_peer.clone();
        let bridge_config = self.bridge_config.clone();
        let bridge_storage_path = self.bridge_storage_path.clone();
        Box::pin(async move {
            let loader = (*ctx.require_at(&self.loader)?).clone();
            let methods = ctx.require_at(&self.methods)?;
            let control = ctx.require_at(&self.control)?;
            let service = Arc::new(LinksService {
                loader,
                storage_path,
                go_plugin_dirs,
                go_runtimes,
                rows: Mutex::new(initial_rows),
                install_locks: Mutex::new(HashMap::new()),
            });

            let (bridge_mux, listener_config) = match bridge_config {
                Some(config) => {
                    let compiled = ValidatedBridgePolicy::compile(config.policy, Some(&local_peer))
                        .map_err(|error| {
                            rutis::Error::from(rutis::host::ErrorKind::PluginFailed(Box::new(
                                error,
                            )))
                        })?;
                    let bound = BoundBridgeListener::bind(config.listener.clone())
                        .await
                        .map_err(|error| {
                            rutis::Error::from(rutis::host::ErrorKind::PluginFailed(Box::new(
                                error,
                            )))
                        })?;
                    let mux = BridgeMux::new(
                        ctx.root_ctx(),
                        local_peer.clone(),
                        compiled,
                        config.listener.path.clone(),
                        config.listener.handshake_timeout(),
                    );
                    mux.set_listen_address(bound.local_addr());
                    ctx.provide_as::<BridgeMux>(mux.clone())?;
                    let stop = CancellationToken::new();
                    let serve_stop = stop.clone();
                    let serve_mux = mux.clone();
                    let serve_control = control.clone();
                    let listener_task = tokio::spawn(async move {
                        let closing = crate::connection::control::closing_token(&serve_control);
                        let activated = tokio::select! {
                            biased;
                            _ = serve_stop.cancelled() => false,
                            _ = closing.cancelled() => false,
                            opened = serve_control.activated() => opened,
                        };
                        if !activated {
                            return;
                        }
                        let linked_stop = CancellationToken::new();
                        let watcher_stop = linked_stop.clone();
                        let serve_stop_watch = serve_stop.clone();
                        let closing_watch = closing.clone();
                        let watcher_mux = serve_mux.clone();
                        let cancel_watcher = tokio::spawn(async move {
                            tokio::select! {
                                _ = serve_stop_watch.cancelled() => {}
                                _ = closing_watch.cancelled() => {}
                            }
                            watcher_mux.stop_accepting();
                            watcher_stop.cancel();
                        });
                        if let Err(error) = bound.serve(serve_mux, linked_stop).await {
                            tracing::error!(%error, "multiplexed bridge listener exited with error");
                        }
                        cancel_watcher.abort();
                    });
                    let shutdown_mux = mux.clone();
                    ctx.effect(move || async move {
                        stop.cancel();
                        shutdown_mux.cancel();
                        let _ = tokio::join!(listener_task, shutdown_mux.shutdown());
                        Ok(())
                    })?;
                    (Some(mux), Some(config.listener))
                }
                None => (None, None),
            };

            let bridge_admin = Arc::new(BridgeAdminService {
                mux: bridge_mux,
                listener_config,
                storage_path: bridge_storage_path,
                local_peer,
                write_lock: Mutex::new(()),
            });

            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.links",
                vec![
                    MethodDecl::new("environments.links.list", false, Interruption::Report),
                    MethodDecl::new("environments.links.set", true, Interruption::Report),
                    MethodDecl::new("environments.links.remove", true, Interruption::Report),
                    MethodDecl::new("environments.links.install", true, Interruption::Report),
                ],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let service = service.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "environments.links.list" => {
                                let _: Empty = params(value)?;
                                reply(service.list().await)
                            }
                            "environments.links.set" => {
                                let request: LinkSetParams = params(value)?;
                                reply(service.set(request).await?)
                            }
                            "environments.links.remove" => {
                                let request: LinkRemoveParams = params(value)?;
                                reply(service.remove(request.id).await?)
                            }
                            "environments.links.install" => {
                                let request: LinkInstallParams = params(value)?;
                                reply(
                                    service
                                        .install_plugin(
                                            &request.plugin,
                                            request.release_url.as_deref(),
                                            request.force,
                                        )
                                        .await?,
                                )
                            }
                            other => {
                                Err(RpcError::invalid(format!("unknown links method: {other}")))
                            }
                        }
                    })
                }),
            )?;

            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.bridge",
                vec![
                    MethodDecl::new("environments.bridge.status", false, Interruption::Report),
                    MethodDecl::new(
                        "environments.bridge.rejections",
                        false,
                        Interruption::Report,
                    ),
                    MethodDecl::new("environments.bridge.disconnect", true, Interruption::Report),
                    MethodDecl::new("environments.bridge.revoke", true, Interruption::Report),
                    MethodDecl::new("environments.bridge.policy.set", true, Interruption::Report),
                ],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let admin = bridge_admin.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "environments.bridge.status" => {
                                let _: Empty = params(value)?;
                                reply(admin.status())
                            }
                            "environments.bridge.rejections" => {
                                let request: BridgeRejectionsParams = params(value)?;
                                reply(admin.rejections(request))
                            }
                            "environments.bridge.disconnect" => {
                                let request: BridgePeerParams = params(value)?;
                                reply(admin.disconnect(request.peer_id).await?)
                            }
                            "environments.bridge.revoke" => {
                                let request: BridgePeerParams = params(value)?;
                                reply(admin.revoke(request.peer_id).await?)
                            }
                            "environments.bridge.policy.set" => {
                                let request: BridgePolicySetParams = params(value)?;
                                reply(admin.set_policy(request.policy).await?)
                            }
                            other => {
                                Err(RpcError::invalid(format!("unknown bridge method: {other}")))
                            }
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
