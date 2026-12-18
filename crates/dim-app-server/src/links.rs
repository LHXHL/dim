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

use crate::methods::ManagementMethods;
use crate::protocol::Empty;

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
    storage_path: Option<PathBuf>,
    go_plugin_dirs: Vec<PathBuf>,
    initial_rows: Vec<LinkRow>,
    go_runtimes: Option<BinaryRuntimesHandle<Go>>,
}

impl LinksPlugin {
    pub(crate) fn new(
        names: &Names<'_>,
        storage_path: Option<PathBuf>,
        go_plugin_dirs: Vec<PathBuf>,
        initial_rows: Vec<LinkRow>,
        go_runtimes: Option<BinaryRuntimesHandle<Go>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            loader: names.key()?,
            methods: names.key()?,
            storage_path,
            go_plugin_dirs,
            initial_rows,
            go_runtimes,
        })
    }
}

impl DynPlugin for LinksPlugin {
    fn name(&self) -> &str {
        "Links"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.loader.erase(), self.methods.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let storage_path = self.storage_path.clone();
        let go_plugin_dirs = self.go_plugin_dirs.clone();
        let initial_rows = self.initial_rows.clone();
        let go_runtimes = self.go_runtimes.clone();
        Box::pin(async move {
            let loader = (*ctx.require_at(&self.loader)?).clone();
            let methods = ctx.require_at(&self.methods)?;
            let service = Arc::new(LinksService {
                loader,
                storage_path,
                go_plugin_dirs,
                go_runtimes,
                rows: Mutex::new(initial_rows),
                install_locks: Mutex::new(HashMap::new()),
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
            Ok(Effect::Done)
        })
    }
}
