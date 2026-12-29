use crate::{
    methods::{ManagementMethods, SelectionScope},
    protocol::canonical_cwd,
    settings::{
        Settings, SettingsError, SettingsFaceError, SettingsScope, SettingsSnapshot,
        SourceDeclaration,
    },
};
use dim_agent_capabilities::{
    file_storage::{FileError, FileStorage, ReadRequest},
    hooks::{
        HookCallbackCancelled, HookCallbackEvent, HookCallbackFn, HookCallbackRegistration,
        HookCallbackReply, HookGroup, HookSourceId, HookSourceSnapshot, HookSourceState,
        HookSources, HookSourcesSnapshot, HookTruncationEvent, HookTruncationSummary,
        HooksDocument, ReadHookSources, RegisterHookCallback, callback_entries, entries,
        validate_matcher,
    },
    host::HostError,
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use dim_agent_runtime::{AgentBuilder, Feature, Names};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

const PROJECT_FILE: &str = ".dimcode/hooks.json";
const PROJECT_FILE_LIMIT_BYTES: u64 = 1024 * 1024;

const HOOKS_SOURCE: &str = "hooks";
const HOOKS_PROJECTS_SOURCE: &str = "hooks-projects";
const HOOKS_PLUGINS_SOURCE: &str = "hooks-plugins";

fn check_hooks_document(value: &serde_json::Value) -> Result<(), &'static str> {
    serde_json::from_value::<HooksDocument>(value.clone())
        .map(|_| ())
        .map_err(|_| "invalid hook document")
}

fn hooks_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: HOOKS_SOURCE.into(),
        user_file: "hooks.json".into(),
        project_file: None,
        schema: serde_json::json!({ "type": "object" }),
        user_only: Vec::new(),
    }
}

async fn read_doc<D: serde::de::DeserializeOwned>(
    settings: &Settings,
    source: &str,
    cancel: &CancellationToken,
) -> std::result::Result<SettingsSnapshot<D>, SettingsFaceError> {
    let snapshot =
        crate::settings::read_private(settings, source, SettingsScope::User, cancel).await?;
    let document = serde_json::from_value(snapshot.document).map_err(|error| {
        SettingsFaceError::InvalidDocument {
            message: error.to_string(),
        }
    })?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}

async fn replace_doc<D: serde::Serialize + serde::de::DeserializeOwned>(
    settings: &Settings,
    source: &str,
    expected_revision: &str,
    document: D,
    cancel: &CancellationToken,
) -> std::result::Result<SettingsSnapshot<D>, SettingsFaceError> {
    let value =
        serde_json::to_value(document).map_err(|error| SettingsFaceError::InvalidDocument {
            message: error.to_string(),
        })?;
    let snapshot = crate::settings::replace_private(
        settings,
        source,
        SettingsScope::User,
        expected_revision,
        value,
        cancel,
    )
    .await?;
    let document = serde_json::from_value(snapshot.document).map_err(|error| {
        SettingsFaceError::InvalidDocument {
            message: error.to_string(),
        }
    })?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HooksProjects {
    #[serde(default)]
    pub enabled: BTreeSet<String>,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}
impl HooksProjects {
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

fn check_hooks_projects(value: &serde_json::Value) -> Result<(), &'static str> {
    let document: HooksProjects =
        serde_json::from_value(value.clone()).map_err(|_| "invalid hook project enablement")?;
    document
        .validate()
        .map_err(|error| error.reason().unwrap_or("invalid hook project enablement"))
}

fn hooks_projects_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: HOOKS_PROJECTS_SOURCE.into(),
        user_file: "hooks-projects.json".into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "enabled": { "type": "array", "default": [] }
            }
        }),
        user_only: Vec::new(),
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
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub dir: PathBuf,
    pub hooks: BTreeMap<String, Vec<HookGroup>>,
}
impl HooksPlugins {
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

fn check_hooks_plugins(value: &serde_json::Value) -> Result<(), &'static str> {
    let document: HooksPlugins =
        serde_json::from_value(value.clone()).map_err(|_| "invalid hook plugin registration")?;
    document
        .validate()
        .map_err(|error| error.reason().unwrap_or("invalid hook plugin registration"))
}

fn hooks_plugins_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: HOOKS_PLUGINS_SOURCE.into(),
        user_file: "hooks-plugins.json".into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "plugins": { "type": "object", "default": {} }
            }
        }),
        user_only: Vec::new(),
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
                schema: registration.schema,
                hooks: registration.hooks,
                disable_all_hooks: false,
            }),
        })
        .collect()
}

struct RegisteredCallbackEntry {
    id: u64,
    registration: HookCallbackRegistration,
}

struct SettingsHookSources {
    settings: Arc<Settings>,
    files: Arc<FileStorage>,
    home: Option<PathBuf>,
    runtime_plugins: Arc<Mutex<BTreeMap<(String, String), HooksPluginDocument>>>,
    runtime_disposers: Arc<Mutex<HashSet<InstanceId>>>,
    runtime_callbacks: Arc<Mutex<Vec<RegisteredCallbackEntry>>>,
    next_callback_id: AtomicU64,
    truncations: Arc<Mutex<HookTruncationSummary>>,
}

impl SettingsHookSources {
    fn register_runtime(
        &self,
        caller: &Ctx,
        plugin: String,
        registration: HooksPluginDocument,
    ) -> std::result::Result<(), HooksFaceError> {
        let owner = caller.instance();
        let owner_key = owner.to_string();
        let needs_disposer = self.runtime_disposers.lock().unwrap().insert(owner);
        if needs_disposer {
            let runtime_plugins = self.runtime_plugins.clone();
            let runtime_disposers = self.runtime_disposers.clone();
            let disposer_key = owner_key.clone();
            if caller
                .effect(move || async move {
                    runtime_plugins
                        .lock()
                        .unwrap()
                        .retain(|(_, entry), _| entry != &disposer_key);
                    runtime_disposers.lock().unwrap().remove(&owner);
                    Ok(())
                })
                .is_err()
            {
                self.runtime_disposers.lock().unwrap().remove(&owner);
                return Err(HooksFaceError::Closed {
                    message: "caller context is closed".into(),
                });
            }
        }
        self.runtime_plugins
            .lock()
            .unwrap()
            .insert((plugin, owner_key), registration);
        Ok(())
    }

    fn withdraw_runtime(&self, caller: &Ctx, plugin: &str) {
        self.runtime_plugins
            .lock()
            .unwrap()
            .remove(&(plugin.to_owned(), caller.instance().to_string()));
    }

    fn register_callback(
        &self,
        caller: &Ctx,
        declaration: RegisterHookCallback,
        callback: HookCallbackFn,
    ) -> std::result::Result<(), HooksFaceError> {
        if declaration.plugin.trim().is_empty() {
            return Err(HooksFaceError::Invalid {
                message: "hook callback plugin name must not be empty".into(),
            });
        }
        if let Err(error) = validate_matcher(declaration.matcher.as_deref()) {
            return Err(HooksFaceError::Invalid {
                message: format!("invalid hook matcher: {error}"),
            });
        }
        if declaration.timeout_ms == Some(0) {
            return Err(HooksFaceError::Invalid {
                message: "hook callback timeoutMs must be positive".into(),
            });
        }
        let id = self.next_callback_id.fetch_add(1, Ordering::Relaxed) + 1;
        let lifetime = CancellationToken::new();
        let registration = HookCallbackRegistration {
            id,
            plugin: declaration.plugin,
            event: declaration.event,
            matcher: declaration.matcher,
            timeout_ms: declaration.timeout_ms,
            on_failure: declaration.on_failure.unwrap_or_default(),
            lifetime: lifetime.clone(),
            callback,
        };
        self.runtime_callbacks
            .lock()
            .unwrap()
            .push(RegisteredCallbackEntry { id, registration });
        let callbacks = Arc::downgrade(&self.runtime_callbacks);
        let effect_lifetime = lifetime.clone();
        if caller
            .effect(move || async move {
                effect_lifetime.cancel();
                if let Some(callbacks) = callbacks.upgrade() {
                    callbacks.lock().unwrap().retain(|entry| entry.id != id);
                }
                Ok(())
            })
            .is_err()
        {
            lifetime.cancel();
            self.runtime_callbacks
                .lock()
                .unwrap()
                .retain(|entry| entry.id != id);
            return Err(HooksFaceError::Closed {
                message: "caller context is closed".into(),
            });
        }
        Ok(())
    }

    fn truncations(&self) -> HookTruncationSummary {
        self.truncations.lock().unwrap().clone()
    }

    fn merge_runtime_sources(&self, sources: &mut Vec<HookSourceSnapshot>) {
        let persisted: BTreeSet<String> = sources
            .iter()
            .filter_map(|source| match &source.id {
                HookSourceId::Plugin(plugin) => Some(plugin.clone()),
                _ => None,
            })
            .collect();
        let mut present = persisted.clone();
        let runtime = self.runtime_plugins.lock().unwrap();
        for ((plugin, _), registration) in runtime.iter() {
            if persisted.contains(plugin) {
                continue;
            }
            present.insert(plugin.clone());
            sources.push(HookSourceSnapshot {
                id: HookSourceId::Plugin(plugin.clone()),
                path: Some(registration.dir.clone()),
                enabled: true,
                state: HookSourceState::Ok,
                document: Some(HooksDocument {
                    schema: registration.schema.clone(),
                    hooks: registration.hooks.clone(),
                    disable_all_hooks: false,
                }),
            });
        }
        drop(runtime);
        let callbacks = self.runtime_callbacks.lock().unwrap();
        for entry in callbacks.iter() {
            if entry.registration.lifetime.is_cancelled() {
                continue;
            }
            if !present.insert(entry.registration.plugin.clone()) {
                continue;
            }
            sources.push(HookSourceSnapshot {
                id: HookSourceId::Plugin(entry.registration.plugin.clone()),
                path: None,
                enabled: true,
                state: HookSourceState::Ok,
                document: None,
            });
        }
    }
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
            let user = read_doc::<HooksDocument>(&self.settings, HOOKS_SOURCE, &cancel)
                .await
                .map_err(host_face_error)?;
            let projects =
                read_doc::<HooksProjects>(&self.settings, HOOKS_PROJECTS_SOURCE, &cancel)
                    .await
                    .map_err(host_face_error)?;
            let plugins = read_doc::<HooksPlugins>(&self.settings, HOOKS_PLUGINS_SOURCE, &cancel)
                .await
                .map_err(host_face_error)?;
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
            self.merge_runtime_sources(&mut sources);
            Ok(HookSourcesSnapshot { sources })
        })
    }

    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn callbacks(&self) -> Vec<HookCallbackRegistration> {
        self.runtime_callbacks
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.registration.clone())
            .collect()
    }

    fn record_truncation(&self, truncation: HookTruncationEvent) {
        let mut stats = self.truncations.lock().unwrap();
        stats.count += 1;
        stats.last = Some(truncation);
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
        self.merge_runtime_sources(&mut sources);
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

fn host_face_error(error: SettingsFaceError) -> dim_agent_capabilities::host::HostError {
    match error {
        SettingsFaceError::Cancelled => {
            dim_agent_capabilities::host::HostError::Cancelled("hook sources read cancelled".into())
        }
        error => host_error_message(error.to_string()),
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
    host: Key<HookSources>,
    service: Key<HooksService>,
    identity: Key<dim_agent_runtime::SessionScope>,
    environments: Option<Key<dim_agent_capabilities::environment::SessionEnvironments>>,
}
impl HookSourcesPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            host: names.key()?,
            service: names.key()?,
            identity: names.key()?,
            environments: names
                .registered::<dim_agent_capabilities::environment::SessionEnvironments>()
                .then(|| names.key::<dim_agent_capabilities::environment::SessionEnvironments>())
                .transpose()?,
        })
    }
}
impl DynPlugin for HookSourcesPlugin {
    fn name(&self) -> &str {
        "HookSources"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.service.erase(), self.identity.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let service = ctx.require_at(&self.service)?;
            let identity = ctx.require_at(&self.identity)?;
            let fallback_cwd = PathBuf::from(
                identity
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config
                    .cwd,
            );
            let ctx_handle = ctx.clone();
            let environments = self.environments.clone();
            let cwd = Arc::new(move || {
                environments
                    .as_ref()
                    .and_then(|key| ctx_handle.get_at(key))
                    .and_then(|envs| {
                        envs.get()
                            .envs
                            .get(dim_agent_capabilities::environment::LOCAL_TARGET)
                            .map(|entry| PathBuf::from(&entry.cwd))
                    })
                    .unwrap_or_else(|| fallback_cwd.clone())
            });
            ctx.provide_at(
                self.host.clone(),
                Arc::new(HookSources::with_workspace_cwd(service, cwd)),
            )?;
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
    truncations: HookTruncationSummary,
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

impl From<SettingsFaceError> for HooksFaceError {
    fn from(error: SettingsFaceError) -> Self {
        let message = error.to_string();
        match error {
            SettingsFaceError::UnknownSource => Self::UnknownSource { message },
            SettingsFaceError::Invalid => Self::Invalid { message },
            SettingsFaceError::InvalidScope { .. } => Self::InvalidScope { message },
            SettingsFaceError::InvalidDocument { .. } => Self::InvalidDocument {
                message,
                reason: None,
            },
            SettingsFaceError::UserOnly { .. } => Self::UserOnly { message },
            SettingsFaceError::Conflict => Self::Conflict { message },
            SettingsFaceError::Unsynced { .. } => Self::Unsynced { message },
            SettingsFaceError::Closed => Self::Closed { message },
            SettingsFaceError::Cancelled => Self::Cancelled { message },
            SettingsFaceError::Storage { .. } | SettingsFaceError::Rejected { .. } => {
                Self::Storage { message }
            }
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

    fn callbacks(&self) -> Vec<HookCallbackRegistration> {
        self.reader.callbacks()
    }

    fn record_truncation(&self, truncation: HookTruncationEvent) {
        self.reader.record_truncation(truncation);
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

fn uses_bare_relative_command(command: &str) -> bool {
    let trimmed = command.trim_start();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn validate_hooks_plugin(
    plugin: &str,
    dir: &str,
    document: serde_json::Value,
) -> crate::settings::Result<HooksPluginDocument> {
    let dir = PathBuf::from(dir);
    serde_json::from_value::<HooksDocument>(document)
        .map_err(|_| SettingsError::Invalid("invalid hook document"))
        .and_then(|document| {
            for handler in document
                .hooks
                .values()
                .flatten()
                .flat_map(|group| &group.hooks)
            {
                if handler
                    .command
                    .as_deref()
                    .is_some_and(uses_bare_relative_command)
                    || handler
                        .command_windows
                        .as_deref()
                        .is_some_and(uses_bare_relative_command)
                {
                    return Err(SettingsError::Invalid(
                        "plugin hook commands run in the workspace; use $DIM_PLUGIN_ROOT/ for bundled scripts",
                    ));
                }
            }
            let registration = HooksPluginDocument {
                schema: document.schema,
                dir,
                hooks: document.hooks,
            };
            HooksPlugins {
                plugins: BTreeMap::from([(plugin.to_owned(), registration.clone())]),
                extra: BTreeMap::new(),
            }
            .validate()
            .map(|()| registration)
        })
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
        let registration = validate_hooks_plugin(&plugin, &dir, document);
        let result = match registration {
            Ok(registration) => {
                self.set_plugin(plugin.clone(), Some(registration), &cancel)
                    .await
            }
            Err(error) => {
                let _ = self.set_plugin(plugin.clone(), None, &cancel).await;
                Err(HooksFaceError::from(error))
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
        result
    }

    pub async fn withdraw(
        &self,
        request: HooksPluginRequest,
    ) -> std::result::Result<(), HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        self.set_plugin(request.plugin.clone(), None, &cancel)
            .await?;
        self.refused.lock().unwrap().remove(&request.plugin);
        Ok(())
    }

    pub fn register_runtime(
        &self,
        caller: &Ctx,
        request: RegisterHooksPlugin,
    ) -> std::result::Result<(), HooksFaceError> {
        let RegisterHooksPlugin {
            plugin,
            dir,
            document,
        } = request;
        let registration = validate_hooks_plugin(&plugin, &dir, document)?;
        self.reader.register_runtime(caller, plugin, registration)
    }

    pub fn withdraw_runtime(
        &self,
        caller: &Ctx,
        request: HooksPluginRequest,
    ) -> std::result::Result<(), HooksFaceError> {
        self.reader.withdraw_runtime(caller, &request.plugin);
        Ok(())
    }

    pub fn register_callback(
        &self,
        caller: &Ctx,
        declaration: RegisterHookCallback,
        handler: impl Fn(
            HookCallbackEvent,
            HookCallbackCancelled,
        )
            -> BoxFuture<'static, std::result::Result<HookCallbackReply, HostError>>
        + Send
        + Sync
        + 'static,
    ) -> std::result::Result<(), HooksFaceError> {
        self.reader
            .register_callback(caller, declaration, Arc::new(handler))
    }

    pub async fn plugins(&self) -> std::result::Result<Vec<String>, HooksFaceError> {
        let cancel = CancellationToken::new();
        let _cancelled = cancel.clone().drop_guard();
        Ok(
            read_doc::<HooksPlugins>(&self.settings, HOOKS_PLUGINS_SOURCE, &cancel)
                .await?
                .document
                .plugins
                .into_keys()
                .collect(),
        )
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
    ) -> std::result::Result<(), HooksFaceError> {
        loop {
            let current =
                read_doc::<HooksPlugins>(&self.settings, HOOKS_PLUGINS_SOURCE, cancel).await?;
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
            match replace_doc(
                &self.settings,
                HOOKS_PLUGINS_SOURCE,
                &current.revision,
                document,
                cancel,
            )
            .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsFaceError::Conflict) => continue,
                Err(error) => return Err(error.into()),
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
            crate::settings::register_private_checked(
                &settings,
                ctx,
                hooks_declaration(),
                check_hooks_document,
            )?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                hooks_projects_declaration(),
                check_hooks_projects,
            )?;
            crate::settings::register_private_checked(
                &settings,
                ctx,
                hooks_plugins_declaration(),
                check_hooks_plugins,
            )?;
            let reader = Arc::new(SettingsHookSources {
                settings: settings.clone(),
                files: files.clone(),
                home: self.product_home.clone(),
                runtime_plugins: Arc::default(),
                runtime_disposers: Arc::default(),
                runtime_callbacks: Arc::default(),
                next_callback_id: AtomicU64::new(0),
                truncations: Arc::default(),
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
                                let user =
                                    read_doc::<HooksDocument>(&settings, HOOKS_SOURCE, &stopping)
                                        .await
                                        .map_err(face_error)?;
                                let projects = read_doc::<HooksProjects>(
                                    &settings,
                                    HOOKS_PROJECTS_SOURCE,
                                    &stopping,
                                )
                                .await
                                .map_err(face_error)?;
                                let plugins = read_doc::<HooksPlugins>(
                                    &settings,
                                    HOOKS_PLUGINS_SOURCE,
                                    &stopping,
                                )
                                .await
                                .map_err(face_error)?;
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
                                        reader.merge_runtime_sources(&mut sources);
                                        HookSourcesSnapshot { sources }
                                    }
                                };
                                let disable_all_hooks = snapshot
                                    .sources
                                    .iter()
                                    .find(|source| source.id == HookSourceId::User)
                                    .and_then(|source| source.document.as_ref())
                                    .is_some_and(|document| document.disable_all_hooks);
                                let mut hooks = entries(&snapshot);
                                hooks.extend(callback_entries(&reader.callbacks()));
                                reply(Catalog {
                                    user_revision: user.revision,
                                    user_document: user.document,
                                    projects_revision: projects.revision,
                                    disable_all_hooks,
                                    sources: snapshot.sources.iter().map(SourceView::of).collect(),
                                    hooks,
                                    truncations: reader.truncations(),
                                })
                            }
                            "hooks.save" => {
                                let p: SaveHooks = params(value)?;
                                let snapshot = replace_doc(
                                    &settings,
                                    HOOKS_SOURCE,
                                    &p.expected_revision,
                                    p.document,
                                    &stopping,
                                )
                                .await
                                .map_err(face_error)?;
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
                                let snapshot = read_doc::<HooksProjects>(
                                    &settings,
                                    HOOKS_PROJECTS_SOURCE,
                                    &stopping,
                                )
                                .await
                                .map_err(face_error)?;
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
                                let snapshot = replace_doc(
                                    &settings,
                                    HOOKS_PROJECTS_SOURCE,
                                    &snapshot.revision,
                                    document,
                                    &stopping,
                                )
                                .await
                                .map_err(face_error)?;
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
            runtime_plugins: Arc::default(),
            runtime_disposers: Arc::default(),
            runtime_callbacks: Arc::default(),
            next_callback_id: AtomicU64::new(0),
            truncations: Arc::default(),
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

    #[test]
    fn plugin_hooks_reject_bare_relative_commands() {
        let dir = std::env::temp_dir().join("dim-hook-plugin");
        let dir = dir.to_str().unwrap();
        for command in [
            "./scripts/check.sh",
            "../shared/check.sh",
            "./scripts/check.sh --config \"$DIM_PLUGIN_ROOT/config.json\"",
            ".\\scripts\\check.cmd",
            "..\\shared\\check.cmd",
        ] {
            let error = validate_hooks_plugin(
                "demo",
                dir,
                serde_json::json!({
                    "hooks": {
                        "PostToolUse": [{
                            "hooks": [{ "type": "command", "command": command }]
                        }]
                    }
                }),
            )
            .err()
            .expect("expected bare relative hook command error");
            assert_eq!(
                error.reason(),
                Some(
                    "plugin hook commands run in the workspace; use $DIM_PLUGIN_ROOT/ for bundled scripts"
                )
            );
        }
        let win_error = validate_hooks_plugin(
            "demo",
            dir,
            serde_json::json!({
                "hooks": {
                    "PostToolUse": [{
                        "hooks": [{
                            "type": "command",
                            "command": "$DIM_PLUGIN_ROOT/scripts/check.sh",
                            "commandWindows": "./scripts/check.cmd"
                        }]
                    }]
                }
            }),
        )
        .err()
        .expect("expected bare relative windows hook command error");
        assert_eq!(
            win_error.reason(),
            Some(
                "plugin hook commands run in the workspace; use $DIM_PLUGIN_ROOT/ for bundled scripts"
            )
        );
        for command in [
            "$DIM_PLUGIN_ROOT/scripts/check.sh",
            "${DIM_PLUGIN_ROOT}/scripts/check.sh",
            "fixture-guard",
        ] {
            validate_hooks_plugin(
                "demo",
                dir,
                serde_json::json!({
                    "hooks": {
                        "PostToolUse": [{
                            "hooks": [{ "type": "command", "command": command }]
                        }]
                    }
                }),
            )
            .unwrap();
        }
    }
}
