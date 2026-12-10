use crate::{
    methods::{ManagementMethods, SelectionScope},
    protocol::canonical_cwd,
    settings::{BusinessDocument, Settings, SettingsError, SettingsScope, SettingsSnapshot},
};
use dim_agent_capabilities::{
    file_storage::{FileError, FileStorage, ReadRequest},
    hooks::{
        HookGroup, HookSourceId, HookSourceSnapshot, HookSourceState, HookSourcesHost,
        HookSourcesSnapshot, HooksDocument, ReadHookSources, entries,
    },
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use dim_agent_runtime::{AgentBuilder, Feature, Names};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const PROJECT_FILE: &str = ".dimcode/hooks.json";
const PROJECT_FILE_LIMIT_BYTES: u64 = 1024 * 1024;

impl BusinessDocument for HooksDocument {
    const NAMESPACE: &'static str = "hooks";
    const USER_FILE: &'static str = "hooks.json";

    fn validate(&self) -> crate::settings::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HooksProjects {
    #[serde(default)]
    pub enabled: BTreeSet<String>,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}
impl BusinessDocument for HooksProjects {
    const NAMESPACE: &'static str = "hooks-projects";
    const USER_FILE: &'static str = "hooks-projects.json";

    fn validate(&self) -> crate::settings::Result<()> {
        if self.extra.contains_key("enabled")
            || self
                .enabled
                .iter()
                .any(|workspace| !Path::new(workspace).is_absolute())
        {
            return Err(SettingsError::Invalid("invalid hook project enablement"));
        }
        Ok(())
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HooksPlugins {
    #[serde(default)]
    pub plugins: BTreeMap<String, HooksPluginDocument>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HooksPluginDocument {
    pub dir: PathBuf,
    pub hooks: BTreeMap<String, Vec<HookGroup>>,
}
impl BusinessDocument for HooksPlugins {
    const NAMESPACE: &'static str = "hooks-plugins";
    const USER_FILE: &'static str = "hooks-plugins.json";

    fn validate(&self) -> crate::settings::Result<()> {
        if self.extra.contains_key("plugins")
            || self
                .plugins
                .iter()
                .any(|(plugin, document)| plugin.trim().is_empty() || !document.dir.is_absolute())
        {
            return Err(SettingsError::Invalid("invalid hook plugin registration"));
        }
        Ok(())
    }
}

fn plugin_sources(documents: HooksPlugins) -> Vec<HookSourceSnapshot> {
    documents
        .plugins
        .into_iter()
        .map(|(plugin, registration)| HookSourceSnapshot {
            id: HookSourceId::Plugin(plugin),
            path: Some(registration.dir),
            enabled: true,
            state: HookSourceState::Ok,
            document: Some(HooksDocument {
                hooks: registration.hooks,
                disable_all_hooks: false,
            }),
        })
        .collect()
}

struct SettingsHookSources {
    settings: Arc<Settings>,
    files: Arc<FileStorage>,
    home: Option<PathBuf>,
}

fn user_source(revision: &str, document: HooksDocument) -> HookSourceSnapshot {
    let missing = revision == "missing";
    HookSourceSnapshot {
        id: HookSourceId::User,
        path: None,
        enabled: true,
        state: if missing {
            HookSourceState::Missing
        } else {
            HookSourceState::Ok
        },
        document: (!missing).then_some(document),
    }
}

impl ReadHookSources for SettingsHookSources {
    fn sources(
        &self,
        cwd: &Path,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, HookSourcesSnapshot> {
        let cwd = cwd.to_path_buf();
        Box::pin(async move {
            let user = crate::settings::read_typed::<HooksDocument>(
                &self.settings,
                SettingsScope::User,
                &cancel,
            )
            .await
            .map_err(host_error)?;
            let projects = crate::settings::read_typed::<HooksProjects>(
                &self.settings,
                SettingsScope::User,
                &cancel,
            )
            .await
            .map_err(host_error)?;
            let plugins = crate::settings::read_typed::<HooksPlugins>(
                &self.settings,
                SettingsScope::User,
                &cancel,
            )
            .await
            .map_err(host_error)?;
            let mut sources = vec![user_source(&user.revision, user.document)];
            if let Some(root) = self
                .settings
                .authorized_projects()
                .into_iter()
                .find(|project| Path::new(&project.cwd) == cwd)
                .map(|project| project.root)
            {
                sources.push(self.project(root, &projects.document, &cancel).await?);
            }
            sources.extend(plugin_sources(plugins.document));
            Ok(HookSourcesSnapshot { sources })
        })
    }

    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }
}

impl SettingsHookSources {
    async fn authorized(
        &self,
        root: usize,
        user: &SettingsSnapshot<HooksDocument>,
        projects: &SettingsSnapshot<HooksProjects>,
        plugins: &SettingsSnapshot<HooksPlugins>,
        cancel: &CancellationToken,
    ) -> Result<HookSourcesSnapshot, dim_agent_capabilities::host::HostError> {
        let mut sources = vec![
            user_source(&user.revision, user.document.clone()),
            self.project(root, &projects.document, cancel).await?,
        ];
        sources.extend(plugin_sources(plugins.document.clone()));
        Ok(HookSourcesSnapshot { sources })
    }

    async fn project(
        &self,
        root: usize,
        projects: &HooksProjects,
        _cancel: &CancellationToken,
    ) -> Result<HookSourceSnapshot, dim_agent_capabilities::host::HostError> {
        let workspace_key = self
            .settings
            .authorized_projects()
            .into_iter()
            .find(|project| project.root == root)
            .map(|project| project.cwd)
            .ok_or_else(|| host_error(SettingsError::Invalid("unauthorized project")))?;
        let path = PathBuf::from(&workspace_key).join(PROJECT_FILE);
        let state = match self
            .files
            .read(ReadRequest {
                path: path.to_string_lossy().into_owned(),
                offset: None,
                length: None,
            })
            .await
        {
            Ok(reply) if reply.data.is_none() => HookSourceState::Missing,
            Ok(reply) if reply.size > PROJECT_FILE_LIMIT_BYTES => {
                HookSourceState::Invalid("file exceeds read byte limit".into())
            }
            Ok(reply) => match reply.data.and_then(|data| data.decode().ok()) {
                None => HookSourceState::Invalid("the hook document is not base64".into()),
                Some(bytes) => match serde_json::from_slice::<HooksDocument>(&bytes) {
                    Ok(document) => {
                        return Ok(HookSourceSnapshot {
                            id: HookSourceId::Project,
                            path: Some(path),
                            enabled: projects.enabled.contains(&workspace_key),
                            state: HookSourceState::Ok,
                            document: Some(document),
                        });
                    }
                    Err(error) => HookSourceState::Invalid(format!(
                        "invalid hook document at line {}, column {}",
                        error.line(),
                        error.column()
                    )),
                },
            },
            Err(FileError::Cancelled { .. }) => {
                return Err(dim_agent_capabilities::host::HostError::Cancelled(
                    "hook sources read cancelled".into(),
                ));
            }
            Err(error) => HookSourceState::Invalid(error.to_string()),
        };
        Ok(HookSourceSnapshot {
            id: HookSourceId::Project,
            path: Some(path),
            enabled: projects.enabled.contains(&workspace_key),
            state,
            document: None,
        })
    }
}

fn host_error(error: SettingsError) -> dim_agent_capabilities::host::HostError {
    match error {
        SettingsError::Cancelled => {
            dim_agent_capabilities::host::HostError::Cancelled("hook sources read cancelled".into())
        }
        error => host_error_message(error.to_string()),
    }
}
fn host_error_message(message: String) -> dim_agent_capabilities::host::HostError {
    dim_agent_capabilities::host::HostError::failed(message)
}

pub fn install(builder: &mut AgentBuilder) {
    crate::register_names(builder.catalog_mut());
    builder.require_feature(Feature::new("HookSources").session("HookSources", |names| {
        Ok(Box::new(HookSourcesPlugin::new(names)?))
    }));
}

struct HookSourcesPlugin {
    host: Key<HookSourcesHost>,
    service: Key<HooksService>,
}
impl HookSourcesPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            host: names.key()?,
            service: names.key()?,
        })
    }
}
impl DynPlugin for HookSourcesPlugin {
    fn name(&self) -> &str {
        "HookSources"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.service.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let service = ctx.require_at(&self.service)?;
            ctx.provide_at(self.host.clone(), Arc::new(HookSourcesHost(service)))?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    revision: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    user_revision: String,
    user_document: HooksDocument,
    projects_revision: String,
    disable_all_hooks: bool,
    sources: Vec<SourceView>,
    hooks: Vec<dim_agent_capabilities::hooks::HookEntry>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceView {
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    enabled: bool,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}
impl SourceView {
    fn of(source: &HookSourceSnapshot) -> Self {
        let (state, message) = match &source.state {
            HookSourceState::Ok => ("ok", None),
            HookSourceState::Missing => ("missing", None),
            HookSourceState::Invalid(message) => ("invalid", Some(message.clone())),
        };
        Self {
            source: source.id.to_string(),
            path: source
                .path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            enabled: source.enabled,
            state,
            message,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveHooks {
    expected_revision: String,
    document: HooksDocument,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetHookProject {
    cwd: String,
    enabled: bool,
    expected_revision: String,
}

fn face_error(error: crate::settings::SettingsFaceError) -> RpcError {
    let kind = match &error {
        crate::settings::SettingsFaceError::Closed => return RpcError::reloading(),
        crate::settings::SettingsFaceError::Cancelled => "operation_interrupted",
        crate::settings::SettingsFaceError::Conflict => "hooks_conflict",
        crate::settings::SettingsFaceError::Invalid
        | crate::settings::SettingsFaceError::InvalidDocument { .. } => "hooks_invalid",
        _ => "hooks_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

fn error(error: SettingsError) -> RpcError {
    let kind = match &error {
        SettingsError::Closed => return RpcError::reloading(),
        SettingsError::Cancelled => "operation_interrupted",
        SettingsError::Conflict => "hooks_conflict",
        SettingsError::Invalid(_) => "hooks_invalid",
        _ => "hooks_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookRefusal {
    pub detail: String,
    pub reason: Option<&'static str>,
}

#[derive(Debug, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum HooksFaceError {
    #[error("{message}")]
    UnknownSource { message: String },
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    InvalidScope { message: String },
    #[error("{message}")]
    InvalidDocument {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'static str>,
    },
    #[error("{message}")]
    UserOnly { message: String },
    #[error("{message}")]
    Conflict { message: String },
    #[error("{message}")]
    Unsynced { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Storage { message: String },
}

impl HooksFaceError {
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::InvalidDocument { reason, .. } => *reason,
            _ => None,
        }
    }
}

impl From<SettingsError> for HooksFaceError {
    fn from(error: SettingsError) -> Self {
        let message = error.to_string();
        let reason = error.reason();
        match error {
            SettingsError::UnknownSource => Self::UnknownSource { message },
            SettingsError::InvalidSource => Self::Invalid { message },
            SettingsError::InvalidScope(_) => Self::InvalidScope { message },
            SettingsError::Document(_)
            | SettingsError::DocumentShape { .. }
            | SettingsError::Invalid(_)
            | SettingsError::Registration { .. } => Self::InvalidDocument { message, reason },
            SettingsError::UserOnlyField(_) => Self::UserOnly { message },
            SettingsError::Conflict => Self::Conflict { message },
            SettingsError::Storage(FileError::Unsynced { .. }) => Self::Unsynced { message },
            SettingsError::Closed => Self::Closed { message },
            SettingsError::Cancelled => Self::Cancelled { message },
            SettingsError::Storage(_) | SettingsError::Persistence | SettingsError::Worker(_) => {
                Self::Storage { message }
            }
        }
    }
}

impl From<dim_agent_capabilities::host::HostError> for HooksFaceError {
    fn from(error: dim_agent_capabilities::host::HostError) -> Self {
        match error {
            dim_agent_capabilities::host::HostError::Cancelled(message) => {
                Self::Cancelled { message }
            }
            dim_agent_capabilities::host::HostError::Failed { message, .. } => {
                Self::Storage { message }
            }
        }
    }
}

#[derive(Clone)]
pub struct HooksService {
    settings: Arc<Settings>,
    refused: Arc<Mutex<BTreeMap<String, HookRefusal>>>,
    reader: Arc<SettingsHookSources>,
}

impl ReadHookSources for HooksService {
    fn sources(
        &self,
        cwd: &Path,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, HookSourcesSnapshot> {
        self.reader.sources(cwd, cancel)
    }

    fn home(&self) -> Option<PathBuf> {
        self.reader.home()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterHooksPlugin {
    pub plugin: String,
    pub dir: String,
    pub document: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HooksPluginRequest {
    pub plugin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSourcesRequest {
    pub cwd: String,
}

#[rutis::service]
impl HooksService {
    pub async fn register(
        &self,
        request: RegisterHooksPlugin,
    ) -> std::result::Result<(), HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        let RegisterHooksPlugin {
            plugin,
            dir,
            document,
        } = request;
        let dir = PathBuf::from(dir);
        let registration = serde_json::from_value::<HooksDocument>(document)
            .map_err(|_| SettingsError::Invalid("invalid hook document"))
            .and_then(|document| {
                let registration = HooksPluginDocument {
                    dir,
                    hooks: document.hooks,
                };
                HooksPlugins {
                    plugins: BTreeMap::from([(plugin.clone(), registration.clone())]),
                    extra: BTreeMap::new(),
                }
                .validate()
                .map(|()| registration)
            });
        let result = match registration {
            Ok(registration) => {
                self.set_plugin(plugin.clone(), Some(registration), &cancel)
                    .await
            }
            Err(error) => {
                let _ = self.set_plugin(plugin.clone(), None, &cancel).await;
                Err(error)
            }
        };
        let mut refused = self.refused.lock().unwrap();
        match &result {
            Err(error) => refused.insert(
                plugin,
                HookRefusal {
                    detail: error.to_string(),
                    reason: error.reason(),
                },
            ),
            Ok(()) => refused.remove(&plugin),
        };
        Ok(result?)
    }

    pub async fn withdraw(
        &self,
        request: HooksPluginRequest,
    ) -> std::result::Result<(), HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        self.refused.lock().unwrap().remove(&request.plugin);
        Ok(self.set_plugin(request.plugin, None, &cancel).await?)
    }

    pub async fn plugins(&self) -> std::result::Result<Vec<String>, HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        Ok(crate::settings::read_typed::<HooksPlugins>(
            &self.settings,
            SettingsScope::User,
            &cancel,
        )
        .await?
        .document
        .plugins
        .into_keys()
        .collect())
    }

    pub fn refusal(&self, request: HooksPluginRequest) -> Option<HookRefusal> {
        self.refused.lock().unwrap().get(&request.plugin).cloned()
    }

    pub async fn sources(
        &self,
        request: HookSourcesRequest,
    ) -> std::result::Result<HookSourcesSnapshot, HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        Ok(self.reader.sources(Path::new(&request.cwd), cancel).await?)
    }
}

impl HooksService {
    async fn set_plugin(
        &self,
        plugin: String,
        registration: Option<HooksPluginDocument>,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        loop {
            let current = crate::settings::read_typed::<HooksPlugins>(
                &self.settings,
                SettingsScope::User,
                cancel,
            )
            .await?;
            let mut document = current.document;
            if document.plugins.get(&plugin) == registration.as_ref() {
                return Ok(());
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
            match crate::settings::replace_typed(
                &self.settings,
                SettingsScope::User,
                &current.revision,
                document,
                cancel,
            )
            .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

pub struct HooksSettingsPlugin {
    settings: Key<Settings>,
    files: Key<FileStorage>,
    methods: Key<ManagementMethods>,
    product_home: Option<PathBuf>,
}
impl HooksSettingsPlugin {
    pub fn new(names: &Names<'_>, product_home: Option<PathBuf>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            files: names.key()?,
            methods: names.key()?,
            product_home,
        })
    }
}
impl DynPlugin for HooksSettingsPlugin {
    fn name(&self) -> &str {
        "HooksSettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.files.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let files = ctx.require_at(&self.files)?;
            let methods = ctx.require_at(&self.methods)?;
            crate::settings::register_typed::<HooksDocument>(&settings, ctx)?;
            crate::settings::register_typed::<HooksProjects>(&settings, ctx)?;
            crate::settings::register_typed::<HooksPlugins>(&settings, ctx)?;
            let reader = Arc::new(SettingsHookSources {
                settings: settings.clone(),
                files: files.clone(),
                home: self.product_home.clone(),
            });
            ctx.provide_as::<HooksService>(Arc::new(HooksService {
                settings: settings.clone(),
                refused: Arc::default(),
                reader: reader.clone(),
            }))?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "hooks",
                ["hooks.catalog", "hooks.save", "hooks.set_enabled"]
                    .into_iter()
                    .map(|name| {
                        MethodDecl::new(name, name != "hooks.catalog", Interruption::Report)
                    })
                    .collect(),
                Arc::new(move |call, stopping, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let settings = settings.clone();
                    let reader = reader.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "hooks.catalog" => {
                                let p: SelectionScope = params(value)?;
                                let user = crate::settings::read_typed::<HooksDocument>(
                                    &settings,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                let projects = crate::settings::read_typed::<HooksProjects>(
                                    &settings,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                let plugins = crate::settings::read_typed::<HooksPlugins>(
                                    &settings,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                let snapshot = match p.cwd {
                                    Some(cwd) => {
                                        let cwd = canonical_cwd(&cwd).await?;
                                        let cwd =
                                            cwd.to_str().map(str::to_owned).ok_or_else(|| {
                                                error(SettingsError::Invalid(
                                                    "project cwd must be UTF-8",
                                                ))
                                            })?;
                                        let root = settings
                                            .authorize_project(
                                                crate::settings::AuthorizeProject { cwd },
                                                dim_agent_capabilities::host::cancelled_on(
                                                    &stopping,
                                                ),
                                            )
                                            .await
                                            .map_err(face_error)?;
                                        reader
                                            .authorized(root, &user, &projects, &plugins, &stopping)
                                            .await
                                            .map_err(|error| {
                                                RpcError::app(
                                                    -32000,
                                                    "hooks_failed",
                                                    error.to_string(),
                                                )
                                            })?
                                    }
                                    None => {
                                        let mut sources = vec![user_source(
                                            &user.revision,
                                            user.document.clone(),
                                        )];
                                        sources.extend(plugin_sources(plugins.document));
                                        HookSourcesSnapshot { sources }
                                    }
                                };
                                let disable_all_hooks = snapshot
                                    .sources
                                    .iter()
                                    .find(|source| source.id == HookSourceId::User)
                                    .and_then(|source| source.document.as_ref())
                                    .is_some_and(|document| document.disable_all_hooks);
                                reply(Catalog {
                                    user_revision: user.revision,
                                    user_document: user.document,
                                    projects_revision: projects.revision,
                                    disable_all_hooks,
                                    sources: snapshot.sources.iter().map(SourceView::of).collect(),
                                    hooks: entries(&snapshot),
                                })
                            }
                            "hooks.save" => {
                                let p: SaveHooks = params(value)?;
                                let snapshot = crate::settings::replace_typed(
                                    &settings,
                                    SettingsScope::User,
                                    &p.expected_revision,
                                    p.document,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                reply(Revision {
                                    revision: snapshot.revision,
                                })
                            }
                            "hooks.set_enabled" => {
                                let p: SetHookProject = params(value)?;
                                let cwd = canonical_cwd(&p.cwd).await?;
                                let cwd = cwd.to_str().map(str::to_owned).ok_or_else(|| {
                                    error(SettingsError::Invalid("project cwd must be UTF-8"))
                                })?;
                                let root = settings
                                    .authorize_project(
                                        crate::settings::AuthorizeProject { cwd },
                                        dim_agent_capabilities::host::cancelled_on(&stopping),
                                    )
                                    .await
                                    .map_err(face_error)?;
                                let workspace = settings
                                    .authorized_projects()
                                    .into_iter()
                                    .find(|project| project.root == root)
                                    .map(|project| project.cwd)
                                    .ok_or_else(|| {
                                        error(SettingsError::Invalid("unauthorized project"))
                                    })?;
                                let snapshot = crate::settings::read_typed::<HooksProjects>(
                                    &settings,
                                    SettingsScope::User,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                if snapshot.revision != p.expected_revision {
                                    return Err(error(SettingsError::Conflict));
                                }
                                let mut document = snapshot.document;
                                let changed = if p.enabled {
                                    document.enabled.insert(workspace)
                                } else {
                                    document.enabled.remove(&workspace)
                                };
                                if !changed {
                                    return reply(Revision {
                                        revision: snapshot.revision,
                                    });
                                }
                                let snapshot = crate::settings::replace_typed(
                                    &settings,
                                    SettingsScope::User,
                                    &snapshot.revision,
                                    document,
                                    &stopping,
                                )
                                .await
                                .map_err(error)?;
                                reply(Revision {
                                    revision: snapshot.revision,
                                })
                            }
                            _ => unreachable!("registered hooks management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{methods::ManagementMethodsPlugin, settings::SettingsPlugin};
    use dim_agent_capabilities::file_storage::FileStoragePlugin;
    use dim_agent_runtime::wait_active;
    use rutis::Ctx;
    use rutis::host::CtxHost;
    use rutis_loader::resolve::Build;
    use std::time::Duration;

    #[tokio::test]
    async fn a_hook_point_reads_sources_without_authorizing_a_project() {
        let home = std::env::temp_dir().join(format!("dim-hooks-read-{}", uuid::Uuid::new_v4()));
        let project = home.join("project");
        std::fs::create_dir_all(project.join(".dimcode")).unwrap();
        std::fs::write(
            project.join(".dimcode/hooks.json"),
            br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"true"}]}]}}"#,
        )
        .unwrap();
        let home = std::fs::canonicalize(home).unwrap();
        let project = home.join("project");
        let root = Ctx::root().unwrap();
        let catalog = crate::catalog();
        let build = Build::default();
        let views = vec![
            root.plugin(FileStoragePlugin::new(vec![home.clone()])),
            root.plugin(SettingsPlugin::new(&Names::copy(&catalog, &build), 0, vec![]).unwrap()),
            root.plugin(
                HooksSettingsPlugin::new(&Names::copy(&catalog, &build), Some(home.clone()))
                    .unwrap(),
            ),
            root.plugin(ManagementMethodsPlugin::typed(&catalog).unwrap()),
        ];
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let settings = root.get::<Settings>().unwrap();
        let files = root.get::<FileStorage>().unwrap();
        let sources = SettingsHookSources {
            settings: settings.clone(),
            files,
            home: Some(home.clone()),
        };
        let snapshot = sources.sources(&project, cancel.clone()).await.unwrap();
        assert_eq!(
            snapshot.sources.len(),
            1,
            "an unauthorized workspace has no project source"
        );
        assert!(
            !settings
                .authorized_projects()
                .iter()
                .any(|authorized| Path::new(&authorized.cwd) == project),
            "a hook point authorized a project"
        );

        settings
            .authorize_project(
                crate::settings::AuthorizeProject {
                    cwd: project.to_string_lossy().into_owned(),
                },
                dim_agent_capabilities::host::cancelled_on(&cancel),
            )
            .await
            .unwrap();
        let snapshot = sources.sources(&project, cancel.clone()).await.unwrap();
        assert_eq!(snapshot.sources.len(), 2);
        assert_eq!(snapshot.sources[1].id, HookSourceId::Project);
        assert!(!snapshot.sources[1].enabled);
        assert!(matches!(snapshot.sources[1].state, HookSourceState::Ok));
        root.shutdown().await.unwrap();
        std::fs::remove_dir_all(&home).unwrap();
    }
}
