pub mod manifest;
mod resources;
pub use resources::{
    PublishFile, ResourceError, ResourcePage, ResourcePageRequest, ResourceRef, ResourceRequest,
    ResourceStat, UiResources,
};

use crate::methods::ManagementMethods;
use dim_agent_capabilities::{
    file_storage::{
        AddRoot, EntryKind, FileStorage, FileStorageRoots, Listing, PathRequest, ReadRequest,
        RootRef, StatKind,
    },
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
use manifest::{Package, Panel};
use resources::{Read, Reads, UiResourcesPlugin, file_error, gone, page_error, read_page};
use rutis::{
    Ctx,
    host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::io::AsyncWriteExt;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub plugin_name: String,
    pub generation: String,
    pub panels: Vec<Panel>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unavailable {
    pub plugin_name: String,
    pub message: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    pub revision: u64,
    pub extensions: Vec<Extension>,
    pub errors: Vec<Unavailable>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionsChanged {
    pub revision: u64,
}
impl rutis::Event for ExtensionsChanged {
    const NAME: &'static str = "uiExtensions/changed";
    type Value = ();
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginRequest {
    pub plugin: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisterRequest {
    pub plugin: String,
    pub name: String,
    #[serde(default)]
    pub package: Option<Package>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionResourceRequest {
    pub generation: String,
    pub path: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionPageRequest {
    pub generation: String,
    pub path: String,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum UiExtensionsError {
    #[error("{message}")]
    InvalidParams { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    UnsupportedVersion { version: u64, message: String },
    #[error("{message}")]
    Rejected { message: String },
    #[error("{message}")]
    ResourceGone { message: String },
    #[error("{message}")]
    ResourceUnavailable { message: String },
}
impl UiExtensionsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidParams { .. } => "invalid_params",
            Self::Closed { .. } => "closed",
            Self::UnsupportedVersion { .. } => "unsupported_version",
            Self::Rejected { .. } => "rejected",
            Self::ResourceGone { .. } => "resource_gone",
            Self::ResourceUnavailable { .. } => "resource_unavailable",
        }
    }
    fn wire(self) -> RpcError {
        let code = self.code();
        RpcError::service(code, self.to_string())
    }
}
impl From<ResourceError> for UiExtensionsError {
    fn from(error: ResourceError) -> Self {
        match error {
            ResourceError::InvalidParams { message } => Self::InvalidParams { message },
            ResourceError::ResourceGone { message } => Self::ResourceGone { message },
            ResourceError::ResourceUnavailable { message } => Self::ResourceUnavailable { message },
            ResourceError::ResourceClosed { message } => Self::Closed { message },
        }
    }
}
struct Snapshot {
    extension: Extension,
    directory: PathBuf,
    paths: BTreeSet<String>,
    reads: Reads,
}
struct Catalog {
    revision: u64,
    entries: BTreeMap<String, Arc<Snapshot>>,
    errors: BTreeMap<String, Unavailable>,
}
impl Catalog {
    fn new(revision: u64) -> Self {
        Self {
            revision,
            entries: BTreeMap::new(),
            errors: BTreeMap::new(),
        }
    }
}

pub(crate) struct Configuration {
    cache: PathBuf,
    sources: Mutex<BTreeMap<String, (String, Package)>>,
    revision: AtomicU64,
}
impl Configuration {
    pub fn new(cache: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            cache,
            sources: Mutex::default(),
            revision: AtomicU64::new(0),
        })
    }
    fn revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }
}

pub struct UiExtensions {
    roots: Arc<FileStorageRoots>,
    configuration: Arc<Configuration>,
    files: Arc<FileStorage>,
    cache: PathBuf,
    catalog: Mutex<Catalog>,
    ctx: Ctx,
    updating: tokio::sync::Mutex<()>,
    reads: Reads,
}

#[rutis::service]
impl UiExtensions {
    pub fn plugins(&self) -> Vec<String> {
        let catalog = self.catalog.lock().unwrap();
        catalog
            .entries
            .keys()
            .chain(catalog.errors.keys())
            .cloned()
            .collect()
    }

    pub fn refusal(&self, request: PluginRequest) -> Option<String> {
        self.catalog
            .lock()
            .unwrap()
            .errors
            .get(&request.plugin)
            .map(|error| error.message.clone())
    }

    pub fn directory(&self) -> Directory {
        let catalog = self.catalog.lock().unwrap();
        Directory {
            revision: catalog.revision,
            extensions: catalog
                .entries
                .values()
                .map(|entry| entry.extension.clone())
                .collect(),
            errors: catalog.errors.values().cloned().collect(),
        }
    }

    pub async fn register(&self, request: RegisterRequest) -> Result<(), UiExtensionsError> {
        if request.plugin.is_empty() {
            return Err(UiExtensionsError::InvalidParams {
                message: "UI plugin id must not be empty".into(),
            });
        }
        let Some(package) = request.package else {
            self.withdraw_plugin(&request.plugin).await;
            return Ok(());
        };
        if request.name.is_empty() {
            return Err(UiExtensionsError::InvalidParams {
                message: "UI plugin name must not be empty".into(),
            });
        }
        if let Package::Supported { root, panels } = &package {
            let path = Path::new(root);
            if !path.is_absolute() || path.parent().is_none() || path.file_name().is_none() {
                return Err(UiExtensionsError::InvalidParams {
                    message: "UI package root must be an absolute directory path".into(),
                });
            }
            manifest::validate_panels(panels)
                .map_err(|message| UiExtensionsError::InvalidParams { message })?;
        }
        self.register_package(&request.plugin, &request.name, &package)
            .await
    }

    pub async fn withdraw(&self, request: PluginRequest) {
        self.withdraw_plugin(&request.plugin).await;
    }

    pub async fn stat(
        &self,
        request: ExtensionResourceRequest,
    ) -> Result<ResourceStat, UiExtensionsError> {
        let read = self.open(&request.generation, &request.path).await?;
        Ok(ResourceStat {
            total: read.total,
            media_type: read.media_type,
            attachment: read.attachment,
        })
    }

    pub async fn read(
        &self,
        request: ExtensionPageRequest,
    ) -> Result<ResourcePage, UiExtensionsError> {
        let read = self.open(&request.generation, &request.path).await?;
        Ok(read_page(
            read,
            request.offset,
            request.limit,
            self.reads.stop.child_token(),
        )
        .await?)
    }
}

impl UiExtensions {
    fn emit_changed(&self, revision: u64) {
        let _ = self.ctx.emit(ExtensionsChanged { revision });
    }
    async fn register_package(
        &self,
        plugin: &str,
        name: &str,
        package: &Package,
    ) -> Result<(), UiExtensionsError> {
        let _update = self.updating.lock().await;
        let _operation = self
            .reads
            .enter()
            .map_err(|error| UiExtensionsError::Closed {
                message: error.to_string(),
            })?;
        self.configuration
            .sources
            .lock()
            .unwrap()
            .insert(plugin.into(), (name.into(), package.clone()));
        let prepared = match package {
            Package::Supported { root, panels } => self
                .prepare(name, Path::new(root), panels)
                .await
                .map_err(|message| UiExtensionsError::ResourceUnavailable { message }),
            Package::Unsupported { version } => Err(UiExtensionsError::UnsupportedVersion {
                version: *version,
                message: format!("Unsupported UI version {version}"),
            }),
            Package::Rejected { message } => Err(UiExtensionsError::Rejected {
                message: message.clone(),
            }),
        };
        let (old, revision) = {
            let mut catalog = self.catalog.lock().unwrap();
            let old = catalog.entries.remove(plugin);
            catalog.errors.remove(plugin);
            match &prepared {
                Ok(snapshot) => {
                    catalog.entries.insert(plugin.into(), snapshot.clone());
                }
                Err(error) => {
                    catalog.errors.insert(
                        plugin.into(),
                        Unavailable {
                            plugin_name: name.into(),
                            message: error.to_string(),
                        },
                    );
                }
            }
            let revision = self.configuration.revision();
            catalog.revision = revision;
            (old, revision)
        };
        self.emit_changed(revision);
        if let Some(old) = old {
            self.remove(old).await;
        }
        prepared.map(|_| ())
    }
    async fn withdraw_plugin(&self, plugin: &str) {
        let _update = self.updating.lock().await;
        self.configuration.sources.lock().unwrap().remove(plugin);
        let (old, revision) = {
            let mut catalog = self.catalog.lock().unwrap();
            let old = catalog.entries.remove(plugin);
            let error = catalog.errors.remove(plugin);
            let revision = if old.is_some() || error.is_some() {
                let revision = self.configuration.revision();
                catalog.revision = revision;
                Some(revision)
            } else {
                None
            };
            (old, revision)
        };
        if let Some(revision) = revision {
            self.emit_changed(revision);
        }
        if let Some(old) = old {
            self.remove(old).await;
        }
    }
    async fn prepare(
        &self,
        name: &str,
        root: &Path,
        panels: &[Panel],
    ) -> Result<Arc<Snapshot>, String> {
        let generation = uuid::Uuid::new_v4().to_string();
        let directory = self.cache.join(&generation);
        crate::create_private_directory(&directory).map_err(|error| error.to_string())?;
        let result = self.copy(root, &directory, panels).await.and_then(|paths| {
            if panels.iter().any(|panel| !paths.contains(&panel.entry)) {
                Err("UI entry disappeared during registration".into())
            } else {
                Ok(paths)
            }
        });
        match result {
            Ok(paths) => Ok(Arc::new(Snapshot {
                extension: Extension {
                    plugin_name: name.into(),
                    generation,
                    panels: panels
                        .iter()
                        .cloned()
                        .map(|mut panel| {
                            panel.icon = panel.icon.filter(|icon| paths.contains(icon));
                            panel
                        })
                        .collect(),
                },
                directory,
                paths,
                reads: Reads::new(self.reads.stop.child_token()),
            })),
            Err(error) => {
                let _ = tokio::fs::remove_dir_all(&directory).await;
                Err(error)
            }
        }
    }
    async fn copy(
        &self,
        root: &Path,
        destination: &Path,
        panels: &[Panel],
    ) -> Result<BTreeSet<String>, String> {
        let cancel = &self.reads.stop;
        let source = self
            .roots
            .add_root(AddRoot {
                path: root
                    .parent()
                    .ok_or("UI root needs a parent")?
                    .to_str()
                    .ok_or("UI root path must be valid UTF-8")?
                    .to_owned(),
            })
            .await
            .map_err(|error| error.to_string())?
            .root;
        let source_path = self
            .files
            .root_path(RootRef { root: source })
            .await
            .map_err(|error| error.to_string())?
            .path;
        let base = PathBuf::from(root.file_name().ok_or("UI root needs a basename")?);
        let mut pending = vec![base.clone()];
        let mut paths = BTreeSet::new();
        while let Some(directory) = pending.pop() {
            let path = Path::new(&source_path)
                .join(&directory)
                .to_str()
                .ok_or("UI resources must have UTF-8 paths")?
                .to_owned();
            let Listing { entries } = self
                .files
                .list(PathRequest { path })
                .await
                .map_err(|error| error.to_string())?;
            for entry in entries {
                let relative = directory.join(entry.name.as_os());
                let target = relative.strip_prefix(&base).expect("descendant of UI root");
                match entry.kind {
                    EntryKind::Directory => {
                        if target.to_str().is_none() {
                            return Err("UI resources must have UTF-8 paths".into());
                        }
                        tokio::fs::create_dir(destination.join(target))
                            .await
                            .map_err(|error| error.to_string())?;
                        pending.push(relative);
                    }
                    EntryKind::File => {
                        if target
                            .extension()
                            .is_some_and(|extension| extension == "map")
                        {
                            continue;
                        }
                        let path = Path::new(&source_path)
                            .join(&relative)
                            .to_str()
                            .ok_or("UI resources must have UTF-8 paths")?
                            .to_owned();
                        let name = target
                            .to_str()
                            .ok_or("UI resources must have UTF-8 paths")?
                            .replace(std::path::MAIN_SEPARATOR, "/");
                        manifest::relative(&name)?;
                        let copied: Result<(), String> = async {
                            let stat = self
                                .files
                                .stat(PathRequest { path: path.clone() })
                                .await
                                .map_err(|error| error.to_string())?;
                            if stat.kind != StatKind::File {
                                return Err("UI resource is not a regular file".into());
                            }
                            let mut output = tokio::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(destination.join(target))
                                .await
                                .map_err(|error| error.to_string())?;
                            let mut offset = 0;
                            while offset < stat.size {
                                let page = self
                                    .files
                                    .read(ReadRequest {
                                        path: path.clone(),
                                        offset: Some(offset),
                                        length: Some(
                                            dim_agent_capabilities::file_storage::PAGE_LIMIT,
                                        ),
                                    })
                                    .await
                                    .map_err(|error| error.to_string())?;
                                let Some(data) = page.data else {
                                    return Err("UI resource disappeared".into());
                                };
                                let bytes = data.decode().map_err(|error| error.to_string())?;
                                if bytes.is_empty() {
                                    break;
                                }
                                output
                                    .write_all(&bytes)
                                    .await
                                    .map_err(|error| error.to_string())?;
                                offset += bytes.len() as u64;
                            }
                            output.flush().await.map_err(|error| error.to_string())?;
                            Ok(())
                        }
                        .await;
                        match copied {
                            Ok(()) => {
                                paths.insert(name);
                            }
                            Err(_)
                                if !cancel.is_cancelled()
                                    && panels
                                        .iter()
                                        .any(|panel| panel.icon.as_deref() == Some(&name))
                                    && !panels.iter().any(|panel| panel.entry == name) =>
                            {
                                let _ = tokio::fs::remove_file(destination.join(target)).await;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    EntryKind::Other => {
                        return Err(
                            "UI roots may contain only regular files and directories".into()
                        );
                    }
                }
            }
        }
        Ok(paths)
    }
    async fn remove(&self, snapshot: Arc<Snapshot>) {
        snapshot.reads.close().await;
        if let Err(error) = tokio::fs::remove_dir_all(&snapshot.directory).await {
            tracing::warn!(%error, "UI snapshot cleanup failed");
        }
    }
    async fn open(&self, generation: &str, relative: &str) -> Result<Read, UiExtensionsError> {
        manifest::relative(relative)
            .map_err(|message| UiExtensionsError::InvalidParams { message })?;
        let snapshot = self
            .catalog
            .lock()
            .unwrap()
            .entries
            .values()
            .find(|entry| entry.extension.generation == generation)
            .cloned()
            .ok_or_else(gone)?;
        let token = snapshot.reads.enter()?;
        if !snapshot.paths.contains(relative) {
            return Err(gone().into());
        }
        let path = snapshot
            .directory
            .join(relative)
            .to_str()
            .ok_or_else(|| file_error("UI cache path is not valid UTF-8"))?
            .to_owned();
        let stat = self
            .files
            .stat(PathRequest { path: path.clone() })
            .await
            .map_err(page_error)?;
        if stat.kind != StatKind::File {
            return Err(gone().into());
        }
        let (media_type, attachment) = mime(relative);
        Ok(Read {
            files: self.files.clone(),
            path,
            total: stat.size,
            stop: snapshot.reads.stop.clone(),
            _token: token,
            media_type: media_type.into(),
            attachment,
        })
    }
    async fn close(&self) {
        self.reads.close().await;
        let _update = self.updating.lock().await;
        let (entries, revision) = {
            let mut catalog = self.catalog.lock().unwrap();
            catalog.errors.clear();
            let entries = std::mem::take(&mut catalog.entries);
            let revision = self.configuration.revision();
            catalog.revision = revision;
            (entries, revision)
        };
        self.emit_changed(revision);
        for entry in entries.into_values() {
            self.remove(entry).await;
        }
        let _ = tokio::fs::remove_dir(&self.cache).await;
    }
}
fn mime(path: &str) -> (&'static str, bool) {
    match Path::new(path).extension().and_then(|part| part.to_str()) {
        Some("js" | "mjs") => ("text/javascript", false),
        Some("css") => ("text/css", false),
        Some("json") => ("application/json", false),
        Some("wasm") => ("application/wasm", false),
        Some("png") => ("image/png", false),
        Some("jpg" | "jpeg") => ("image/jpeg", false),
        Some("svg") => ("image/svg+xml", false),
        Some("webp") => ("image/webp", false),
        Some("gif") => ("image/gif", false),
        Some("avif") => ("image/avif", false),
        Some("woff") => ("font/woff", false),
        Some("woff2") => ("font/woff2", false),
        Some("txt") => ("text/plain", false),
        _ => ("application/octet-stream", true),
    }
}

pub(crate) struct UiExtensionsPlugin {
    files: Key<FileStorage>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    configuration: Arc<Configuration>,
}
impl UiExtensionsPlugin {
    pub fn new(names: &Names<'_>, configuration: Arc<Configuration>) -> rutis::Result<Self> {
        Ok(Self {
            files: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            configuration,
        })
    }
}
impl DynPlugin for UiExtensionsPlugin {
    fn name(&self) -> &str {
        "UiExtensions"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.files.erase(), self.methods.erase(), self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let files = ctx.require_at(&self.files)?;
            let roots = ctx.get::<FileStorageRoots>().ok_or_else(|| {
                ErrorKind::PluginFailed("UiExtensions FileStorageRoots is unavailable".into())
            })?;
            crate::create_private_directory(&self.configuration.cache)
                .map_err(|error| ErrorKind::PluginFailed(error.into()))?;
            let mut stale = tokio::fs::read_dir(&self.configuration.cache)
                .await
                .map_err(|error| ErrorKind::PluginFailed(error.into()))?;
            while let Some(entry) = stale
                .next_entry()
                .await
                .map_err(|error| ErrorKind::PluginFailed(error.into()))?
            {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok())
                {
                    tokio::fs::remove_dir_all(entry.path())
                        .await
                        .map_err(|error| ErrorKind::PluginFailed(error.into()))?;
                }
            }
            let cache = self
                .configuration
                .cache
                .join(uuid::Uuid::new_v4().to_string());
            crate::create_private_directory(&cache)
                .map_err(|error| ErrorKind::PluginFailed(error.into()))?;
            let cache_root = self
                .configuration
                .cache
                .to_str()
                .ok_or_else(|| ErrorKind::PluginFailed("UI cache path must be valid UTF-8".into()))?
                .to_owned();
            let service = Arc::new(UiExtensions {
                roots,
                configuration: self.configuration.clone(),
                files,
                cache,
                catalog: Mutex::new(Catalog::new(self.configuration.revision())),
                ctx: ctx.clone(),
                updating: tokio::sync::Mutex::new(()),
                reads: Reads::new(ctx.cancellation_token()),
            });
            let cleanup = service.clone();
            ctx.effect(move || async move {
                cleanup.close().await;
                Ok(())
            })?;
            service
                .roots
                .add_root(AddRoot { path: cache_root })
                .await
                .map_err(|error| ErrorKind::PluginFailed(error.to_string().into()))?;
            let sources = self.configuration.sources.lock().unwrap().clone();
            for (plugin, (name, package)) in sources {
                if let Err(error) = service.register_package(&plugin, &name, &package).await {
                    tracing::warn!(%plugin, %error, "UI content restore refused");
                }
            }
            let handler = service.clone();
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "ui.extensions",
                vec![
                    MethodDecl::new("ui.extensions.list", false, Interruption::Report),
                    MethodDecl::new("ui.extensions.read", false, Interruption::Report),
                ],
                Arc::new(move |call, stop, _progress| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let service = handler.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "ui.extensions.list" => {
                                let _: crate::protocol::Empty = params(value)?;
                                reply(service.directory())
                            }
                            "ui.extensions.read" => {
                                let request: ExtensionPageRequest = params(value)?;
                                let page = tokio::select! {
                                    biased;
                                    _ = stop.cancelled() => Err(gone().into()),
                                    page = service.read(request) => page,
                                }
                                .map_err(UiExtensionsError::wire)?;
                                reply(page)
                            }
                            _ => unreachable!("registered ui.extensions method"),
                        }
                    })
                }),
            )?;
            ctx.require_at(&self.parts)?.register(
                ctx,
                PartScope::Session,
                "UiResources",
                |mount| Ok(Some(Box::new(UiResourcesPlugin::new(mount.names)?))),
            )?;
            ctx.provide_as::<UiExtensions>(service)?;
            Ok(Effect::Done)
        })
    }
}
