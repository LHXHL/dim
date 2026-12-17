use std::path::PathBuf;
use std::sync::Arc;

use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
pub use dim_endpoint::links::{
    LINKS_LAYER, LinkRow, LinksFile, RUTIS_SESSIONS_SERVICE, go_resolver, go_spawner, links_layer,
    read_links_file, validate_link_id, validate_link_rows, write_links_file,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, Key, TypeKey};
use rutis_loader::Loader;
use rutis_loader::report::EntryStatus;
use rutis_loader::runtime::binary::{BinaryRuntimeState, BinaryRuntimesHandle};
use rutis_loader::runtime::go::Go;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::methods::ManagementMethods;
use crate::protocol::Empty;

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
    go_runtimes: Option<BinaryRuntimesHandle<Go>>,
    rows: Mutex<Vec<LinkRow>>,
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
        LinksListReply { links, go_runtimes }
    }

    async fn set(&self, row: LinkRow) -> Result<LinkStatusEntry, RpcError> {
        row.validate().map_err(RpcError::invalid)?;
        let mut rows = self.rows.lock().await;
        let previous = rows.clone();
        match rows.iter_mut().find(|existing| existing.id == row.id) {
            Some(existing) => *existing = row.clone(),
            None => rows.push(row.clone()),
        }
        if let Err(error) = self.apply(&rows).await {
            *rows = previous;
            let _ = self.apply(&rows).await;
            return Err(error);
        }
        Ok(self.describe(row))
    }

    async fn remove(&self, id: String) -> Result<LinkRemoveReply, RpcError> {
        validate_link_id(&id).map_err(RpcError::invalid)?;
        let mut rows = self.rows.lock().await;
        let previous = rows.clone();
        let Some(index) = rows.iter().position(|existing| existing.id == id) else {
            return Err(RpcError::service(
                "link_not_found",
                format!("link {id:?} is not configured"),
            ));
        };
        rows.remove(index);
        if let Err(error) = self.apply(&rows).await {
            *rows = previous;
            let _ = self.apply(&rows).await;
            return Err(error);
        }
        Ok(LinkRemoveReply { removed: true, id })
    }

    async fn apply(&self, rows: &[LinkRow]) -> Result<(), RpcError> {
        if let Some(path) = &self.storage_path {
            write_links_file(path, rows)
                .map_err(|error| RpcError::service("links_persist_failed", error))?;
        }
        let next = links_layer(rows);
        let mut layers = self.loader.layers();
        match layers.iter_mut().find(|layer| layer.name == LINKS_LAYER) {
            Some(layer) => layer.patches = next.patches,
            None => layers.push(next),
        }
        let report = self
            .loader
            .reconcile(layers, None)
            .await
            .map_err(|error| RpcError::service("links_reconcile_failed", error.to_string()))?;
        if let Some(issue) = report.issues.first() {
            return Err(RpcError::service("links_invalid", format!("{issue:?}")));
        }
        Ok(())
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
    initial_rows: Vec<LinkRow>,
    go_runtimes: Option<BinaryRuntimesHandle<Go>>,
}

impl LinksPlugin {
    pub(crate) fn new(
        names: &Names<'_>,
        storage_path: Option<PathBuf>,
        initial_rows: Vec<LinkRow>,
        go_runtimes: Option<BinaryRuntimesHandle<Go>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            loader: names.key()?,
            methods: names.key()?,
            storage_path,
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
        let initial_rows = self.initial_rows.clone();
        let go_runtimes = self.go_runtimes.clone();
        Box::pin(async move {
            let loader = (*ctx.require_at(&self.loader)?).clone();
            let methods = ctx.require_at(&self.methods)?;
            let service = Arc::new(LinksService {
                loader,
                storage_path,
                go_runtimes,
                rows: Mutex::new(initial_rows),
            });
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.links",
                vec![
                    MethodDecl::new("environments.links.list", false, Interruption::Report),
                    MethodDecl::new("environments.links.set", true, Interruption::Report),
                    MethodDecl::new("environments.links.remove", true, Interruption::Report),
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
                                let row: LinkRow = params(value)?;
                                reply(service.set(row).await?)
                            }
                            "environments.links.remove" => {
                                let request: LinkRemoveParams = params(value)?;
                                reply(service.remove(request.id).await?)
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
