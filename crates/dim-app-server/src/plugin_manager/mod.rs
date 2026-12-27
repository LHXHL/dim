pub(crate) mod acquire;
mod management;
mod record;
pub mod runtime_manager;
pub mod session_typescript;
mod tools;

use crate::hooks_settings::HooksService;
use crate::mcp::McpService;
use crate::methods::ManagementMethods;
use crate::settings::{Settings, SettingsScope};
use crate::ui::extensions::UiExtensions;
use acquire::PluginsDir;
use dim_agent_capabilities::methods::{Interruption, MethodCall, MethodDecl, Progress, RpcError};
use dim_agent_capabilities::skills::{PluginRoot, SkillIssue, SkillRoot, SkillsCatalog};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
pub use record::Defaults;
use record::{Choice, Installed, Kind, Manifest, Record, Source};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_loader::report::{EntryInfo, EntryStatus};
use rutis_loader::{Loader, LoaderError, Patch, ServiceCatalog};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

pub const LAYER: &str = "plugins";

#[derive(Clone, Debug)]
pub struct PluginError {
    pub code: &'static str,
    pub message: String,
}
impl PluginError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl From<PluginError> for RpcError {
    fn from(error: PluginError) -> Self {
        RpcError::service(error.code, error.message)
    }
}

fn not_found(what: &str) -> PluginError {
    PluginError::new("plugin_not_found", format!("no plugin {what:?}"))
}

fn packages_error(error: crate::plugin_manager::runtime_manager::PackagesError) -> PluginError {
    let code = match error.code {
        "node_unavailable" => "node_unavailable",
        _ => "dependencies_failed",
    };
    PluginError::new(code, error.message)
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Code => "code",
        Kind::Skills => "skills",
        Kind::Mcp => "mcp",
        Kind::Hooks => "hooks",
        Kind::Ui => "ui",
    }
}

fn withdraw_error(errors: &[(Kind, String)]) -> PluginError {
    let message = errors
        .iter()
        .map(|(kind, error)| format!("{}: {error}", kind_name(*kind)))
        .collect::<Vec<_>>()
        .join("; ");
    PluginError::new("withdraw_failed", message)
}

fn cleanup_placed(dirs: &PluginsDir, placed: Option<PathBuf>) {
    if let Some(dir) = placed {
        let _ = dirs.delete(&dir);
        if let Some(parent) = dir.parent()
            && std::fs::read_dir(parent).is_ok_and(|mut d| d.next().is_none())
        {
            let _ = dirs.delete(parent);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Use {
    Builtin,
    Default,
    Installed(String),
}
impl Use {
    fn wire(&self) -> &str {
        match self {
            Use::Builtin => "builtin",
            Use::Default => "default",
            Use::Installed(id) => id,
        }
    }
}

fn row_id(name: &str) -> String {
    format!("plugin:{name}")
}

fn own_id<'a>(name: &'a str, used: &'a Use) -> Option<&'a str> {
    match used {
        Use::Installed(id) => Some(id),
        Use::Default => Some(name),
        Use::Builtin => None,
    }
}

fn python_package(id: &str) -> String {
    id.replace('-', "_")
}

fn module(name: &str, id: &str, dir: &Path, code: &record::Code) -> String {
    if code.entry.extension().and_then(|e| e.to_str()) != Some("py") {
        let entry = code.entry.to_string_lossy();
        if code.isolated {
            return format!(
                "{}:{entry}",
                crate::plugin_manager::session_typescript::isolated_node_row(name)
            );
        }
        return entry.into_owned();
    }
    let relative = code.entry.trim_prefix(dir);
    let module: Vec<_> = relative
        .with_extension("")
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    format!("py:{}.{}", python_package(id), module.join("."))
}

fn is_python(code: &record::Code) -> bool {
    code.entry.extension().and_then(|e| e.to_str()) == Some("py")
}

pub(crate) struct State {
    record_path: PathBuf,
    dirs: PluginsDir,
    files: Option<PathBuf>,
    defaults: Defaults,
    configs: BTreeMap<String, Value>,
    record: Mutex<Record>,
    pub(crate) refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
    builtins: OnceLock<BTreeSet<String>>,
    catalog: OnceLock<ServiceCatalog>,
    applying: tokio::sync::Mutex<()>,
    fs: tokio::sync::Mutex<()>,
    update_errors: Mutex<BTreeMap<String, PluginError>>,
    content_started: AtomicBool,
    content_ready: tokio::sync::Notify,
    reacquire_started: AtomicBool,
}

pub(crate) struct StartupLayer {
    pub patches: Vec<Patch>,
    pub off: Vec<String>,
    pub locked: Vec<String>,
}

impl State {
    pub fn read(
        home: &Path,
        files: Option<&Path>,
        defaults: Option<&Path>,
        configs: &BTreeMap<String, Value>,
        catalog: &mut ServiceCatalog,
    ) -> Result<Arc<Self>, String> {
        let record_path = home.join("plugins.json");
        let record = Record::read(&record_path).map_err(|e| e.to_string())?;
        let mut defaults = match defaults {
            Some(path) => Defaults::read(path)?,
            None => Defaults::default(),
        };
        for (name, dir) in &mut defaults.plugins {
            *dir = std::fs::canonicalize(&*dir)
                .map_err(|error| format!("default plugin {name} at {}: {error}", dir.display()))?;
        }
        let dirs = PluginsDir::new(home);
        let keep: Vec<PathBuf> = record
            .installed
            .iter()
            .map(|entry| entry.dir.clone())
            .collect();
        dirs.clean(&keep);
        let none = BTreeSet::new();
        for name in names(&record, &defaults, &none) {
            let Some(used) = using(&record, &defaults, &none, &name) else {
                continue;
            };
            let Some(dir) = dir_of(&record, &defaults, &name, &used) else {
                continue;
            };
            if let Ok(Manifest {
                code: Some(code), ..
            }) = manifest_used(&record, &used, &dir)
            {
                register_names(catalog, &code);
            }
        }
        Ok(Arc::new(Self {
            record_path,
            dirs,
            files: files.map(Path::to_owned),
            defaults,
            configs: configs.clone(),
            record: Mutex::new(record),
            refusals: Arc::new(Mutex::new(BTreeMap::new())),
            builtins: OnceLock::new(),
            catalog: OnceLock::new(),
            applying: tokio::sync::Mutex::new(()),
            fs: tokio::sync::Mutex::new(()),
            update_errors: Mutex::new(BTreeMap::new()),
            content_started: AtomicBool::new(false),
            content_ready: tokio::sync::Notify::new(),
            reacquire_started: AtomicBool::new(false),
        }))
    }

    pub fn layer(
        &self,
        builtins: BTreeSet<String>,
        catalog: ServiceCatalog,
    ) -> Result<StartupLayer, String> {
        for name in self.defaults.optional.keys() {
            if builtins.contains(name) {
                return Err(format!(
                    "optional plugin {name} is also a built-in plugin's name"
                ));
            }
        }
        let mut locked_rows = Vec::new();
        for name in &self.defaults.locked {
            if self.defaults.plugins.contains_key(name) && !builtins.contains(name) {
                locked_rows.push(row_id(name));
            } else if !builtins.contains(name) {
                return Err(format!("locked plugin {name} is not part of this build"));
            }
        }
        let _ = self.builtins.set(builtins);
        let _ = self.catalog.set(catalog);
        let record = self.record.lock().unwrap().clone();
        let (patches, off, _) = self.derive(&record);
        Ok(StartupLayer {
            patches,
            off,
            locked: locked_rows,
        })
    }

    fn config_of(&self, name: &str, config: &Value) -> Value {
        let mut config = config.clone();
        if let Some(patch) = self.configs.get(name) {
            merge(&mut config, patch);
        }
        config
    }

    fn derive(&self, record: &Record) -> (Vec<Patch>, Vec<String>, Vec<String>) {
        let builtins = self.builtins.get().expect("set at startup");
        let catalog = self.catalog.get().expect("set at startup");
        let mut rows = Vec::new();
        let mut patches = Vec::new();
        let mut off = Vec::new();
        let mut unreadable = Vec::new();
        for name in names(record, &self.defaults, builtins) {
            let used = using(record, &self.defaults, builtins, &name);
            if builtins.contains(&name) && used != Some(Use::Builtin) {
                patches.push(Patch {
                    id: Some(name.clone()),
                    overrides: [("disabled".to_owned(), Value::Bool(true))]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                });
                off.push(name.clone());
            }
            let Some(dir) = used
                .as_ref()
                .and_then(|used| dir_of(record, &self.defaults, &name, used))
            else {
                continue;
            };
            let used = used.as_ref().expect("a plugin in use has a directory");
            match manifest_used(record, used, &dir) {
                Ok(Manifest {
                    code: Some(code), ..
                }) if missing_instance_names(catalog, &code).is_empty() => {
                    self.provide_data_dir(&name, used);
                    let id = own_id(&name, used).expect("not a built-in");
                    if is_python(&code)
                        && let Err(error) = self.dirs.python_link(&python_package(id), &dir)
                    {
                        tracing::warn!(%name, %error, "Python plugin link refused");
                    }
                    if code.isolated {
                        let iso =
                            crate::plugin_manager::session_typescript::isolated_node_row(&name);
                        rows.push(json!({
                            "id": iso,
                            "name": crate::plugin_manager::session_typescript::isolated_node_module(&iso),
                        }));
                    }
                    let config = self.config_of(&name, &code.config);
                    rows.push(row_value(&name, id, &dir, &code, config));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    if let Some(plugin) = own_id(&name, used) {
                        unreadable.push(plugin.to_owned());
                    }
                }
            }
        }
        patches.insert(
            0,
            Patch {
                insert: Some(rows),
                ..Default::default()
            },
        );
        (patches, off, unreadable)
    }
}
impl State {
    pub(crate) async fn startup_content(&self, owners: &Owners) {
        self.reconcile_content(owners, &CONTENT).await;
        self.content_started.store(true, Ordering::Release);
        self.content_ready.notify_one();
    }

    async fn after_content_start(&self) {
        loop {
            let ready = self.content_ready.notified();
            if self.content_started.load(Ordering::Acquire) {
                return;
            }
            ready.await;
        }
    }

    async fn reconcile_content(&self, owners: &Owners, kinds: &[Kind]) {
        let record = self.record.lock().unwrap().clone();
        let builtins = self.builtins.get().expect("set at startup");
        let mut in_use = BTreeSet::new();
        for name in names(&record, &self.defaults, builtins) {
            let Some(used @ (Use::Default | Use::Installed(_))) =
                using(&record, &self.defaults, builtins, &name)
            else {
                continue;
            };
            let Some(dir) = dir_of(&record, &self.defaults, &name, &used) else {
                continue;
            };
            let plugin = own_id(&name, &used).expect("not a built-in").to_owned();
            match Manifest::read(&dir) {
                Ok(manifest) => {
                    let mut outcome = Outcome::default();
                    owners
                        .register(&plugin, &dir, &manifest, kinds, &mut outcome)
                        .await;
                    log_refused(&plugin, &outcome);
                    in_use.insert(plugin);
                }
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    let _ = owners.withdraw(&plugin, kinds).await;
                }
            }
        }
        for plugin in owners.held(kinds).await {
            if !in_use.contains(&plugin) {
                let _ = owners.withdraw(&plugin, kinds).await;
            }
        }
    }

    fn provide_data_dir(&self, name: &str, used: &Use) {
        let (Some(root), Some(id)) = (&self.files, own_id(name, used)) else {
            return;
        };
        if let Err(error) = acquire::check_id(id) {
            tracing::warn!(%name, %error, "no plugin data directory");
            return;
        }
        let dir = root.join(id);
        let result = match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                match std::fs::canonicalize(&dir) {
                    Ok(resolved) if resolved == dir => Ok(()),
                    _ => Err("it leaves the plugin files root".to_owned()),
                }
            }
            Ok(_) => Err("it exists and is not a directory".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                private_dir(&dir).map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            tracing::warn!(dir = %dir.display(), %error, "plugin data directory refused");
        }
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn register_names(catalog: &mut ServiceCatalog, code: &record::Code) {
    for (service, group) in &code.instance_names {
        if matches!(
            dim_agent_runtime::names::registered_key(catalog, service),
            Err(LoaderError::UnknownService(_))
        ) {
            catalog.register_shared_instance(service, group.as_str().unwrap_or_default());
        }
    }
    for service in code.provides.keys() {
        if let Err(LoaderError::UnknownService(_)) =
            dim_agent_runtime::names::registered_key(catalog, service)
        {
            catalog.register_shared(service);
        }
    }
}

fn missing_instance_names(catalog: &ServiceCatalog, code: &record::Code) -> Vec<String> {
    code.instance_names
        .iter()
        .filter(|(service, group)| {
            !matches!(
                dim_agent_runtime::names::registered_key(catalog, service),
                Err(LoaderError::OutsideInstance { group: held, .. })
                    if Some(held.as_str()) == group.as_str()
            )
        })
        .map(|(service, _)| service.clone())
        .collect()
}

fn merge(value: &mut Value, patch: &Value) {
    match (value, patch) {
        (Value::Object(value), Value::Object(patch)) => {
            for (key, member) in patch {
                match value.get_mut(key) {
                    Some(existing) => merge(existing, member),
                    None => {
                        value.insert(key.clone(), member.clone());
                    }
                }
            }
        }
        (value, patch) => *value = patch.clone(),
    }
}

fn row_value(name: &str, id: &str, dir: &Path, code: &record::Code, config: Value) -> Value {
    json!({
        "id": row_id(name),
        "name": module(name, id, dir, code),
        "inject": code.inject,
        "config": config,
    })
}

fn names(record: &Record, defaults: &Defaults, builtins: &BTreeSet<String>) -> BTreeSet<String> {
    builtins
        .iter()
        .chain(defaults.plugins.keys())
        .chain(defaults.optional.keys())
        .chain(record.installed.iter().map(|entry| &entry.name))
        .chain(record.names.keys())
        .cloned()
        .collect()
}

fn shipped(defaults: &Defaults, builtins: &BTreeSet<String>, name: &str) -> Option<Use> {
    if builtins.contains(name) {
        Some(Use::Builtin)
    } else if defaults.plugins.contains_key(name) {
        Some(Use::Default)
    } else {
        None
    }
}

fn using(
    record: &Record,
    defaults: &Defaults,
    builtins: &BTreeSet<String>,
    name: &str,
) -> Option<Use> {
    if defaults.locked.iter().any(|locked| locked == name) {
        return shipped(defaults, builtins, name);
    }
    let choice = record.names.get(name).cloned().unwrap_or_default();
    if choice.off {
        return None;
    }
    match choice.use_.as_deref() {
        None => shipped(defaults, builtins, name),
        Some("builtin") => builtins.contains(name).then_some(Use::Builtin),
        Some("default") => {
            if defaults.plugins.contains_key(name) {
                Some(Use::Default)
            } else {
                builtins.contains(name).then_some(Use::Builtin)
            }
        }
        Some(id) => record
            .installed(id)
            .filter(|entry| entry.name == name)
            .map(|_| Use::Installed(id.to_owned())),
    }
}

fn dir_of(record: &Record, defaults: &Defaults, name: &str, used: &Use) -> Option<PathBuf> {
    match used {
        Use::Builtin => None,
        Use::Default => defaults.plugins.get(name).cloned(),
        Use::Installed(id) => record.installed(id).map(|entry| entry.dir.clone()),
    }
}

fn optional_source<'a>(record: &'a Record, used: &Use) -> Option<&'a str> {
    let Use::Installed(id) = used else {
        return None;
    };
    match record.installed(id).map(|entry| &entry.source) {
        Some(Source::Optional { optional }) => Some(optional),
        _ => None,
    }
}

fn manifest_used(record: &Record, used: &Use, dir: &Path) -> Result<Manifest, PluginError> {
    let manifest = Manifest::read(dir)?;
    match optional_source(record, used) {
        Some(_) => manifest.require_version(),
        None => Ok(manifest),
    }
}

#[derive(Default)]
struct Outcome {
    status: Option<Value>,
    skipped: Vec<Kind>,
    refused: Vec<Refusal>,
    restart_required: bool,
}
impl Outcome {
    fn into_map(self) -> Map<String, Value> {
        let mut map = self
            .status
            .and_then(|s| s.as_object().cloned())
            .unwrap_or_default();
        if !self.skipped.is_empty() {
            map.insert("skipped".into(), json!(self.skipped));
        }
        if !self.refused.is_empty() {
            map.insert("refused".into(), json!(refused_entries(&self.refused)));
        }
        if self.restart_required {
            map.insert("restartRequired".into(), json!(true));
        }
        map
    }
}

struct Change {
    before: Option<Use>,
    after: Option<Use>,
}

fn log_refused(plugin: &str, outcome: &Outcome) {
    for (kind, error, _) in &outcome.refused {
        let name = serde_json::to_value(kind).unwrap_or_default();
        tracing::warn!(
            %plugin,
            kind = name.as_str().unwrap_or_default(),
            %error,
            "plugin content refused",
        );
    }
}

#[derive(Clone)]
pub(crate) struct Manager {
    state: Arc<State>,
    loader: Arc<Loader>,
    ctx: Ctx,
    runtimes: Key<crate::plugin_manager::runtime_manager::RuntimeService>,
    owners: Owners,
    settings: Key<Settings>,
}

#[derive(Clone)]
pub(crate) struct PluginOperations {
    manager: Arc<Mutex<Option<Manager>>>,
}

impl PluginOperations {
    fn new(manager: Manager) -> Self {
        Self {
            manager: Arc::new(Mutex::new(Some(manager))),
        }
    }

    fn withdraw(&self) {
        *self.manager.lock().unwrap() = None;
    }

    fn manager(&self) -> Result<Manager, PluginError> {
        self.manager
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| PluginError::new("plugin_unavailable", "PluginManager is reloading"))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        self.manager()?.call(method, params, None, cancel).await
    }

    pub async fn config(
        &self,
        name: &str,
        set: Option<(String, Value)>,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let manager = self.manager().map_err(|error| error.to_string())?;
        let (settings, sources) = manager
            .sources(name)
            .map_err(|error: PluginError| error.to_string())?;
        let Some(settings) = settings.filter(|_| !sources.is_empty()) else {
            return match set {
                None => Ok(json!({"name": name, "sources": []})),
                Some(_) => Err(format!(
                    "plugin {name:?} has no Settings source now; a plugin registers its sources while it runs"
                )),
            };
        };
        let Some((key, value)) = set else {
            let mut shown = Vec::new();
            for source in &sources {
                let name = &source.id.source;
                shown.push(
                    match settings
                        .agent_read(
                            crate::settings::ReadUser {
                                source: name.clone(),
                                scope: SettingsScope::User,
                            },
                            dim_agent_capabilities::host::cancelled_on(cancel),
                        )
                        .await
                    {
                        Ok(view) => json!({
                            "source": name,
                            "document": view.document,
                            "writeOnlySet": view.write_only,
                            "schema": source.schema,
                            "userOnly": source.user_only,
                        }),
                        Err(error) => json!({"source": name, "error": error.to_string()}),
                    },
                );
            }
            return Ok(json!({"name": name, "sources": shown}));
        };
        let (source, member) = match sources.as_slice() {
            [only] => (only, key.as_str()),
            _ => key
                .split_once('.')
                .and_then(|(source, member)| {
                    sources
                        .iter()
                        .find(|declared| declared.id.source == source)
                        .map(|declared| (declared, member))
                })
                .ok_or_else(|| {
                    let names: Vec<_> = sources.iter().map(|s| s.id.source.as_str()).collect();
                    format!(
                        "plugin {name:?} has several sources ({}); write the key as <source>.<key>",
                        names.join(", ")
                    )
                })?,
        };
        let source_name = source.id.source.clone();
        let pointer = format!("/{}", member.replace('~', "~0").replace('/', "~1"));
        let view = settings
            .agent_set(
                crate::settings::AgentSet {
                    source: source_name.clone(),
                    scope: SettingsScope::User,
                    pointer,
                    value,
                },
                dim_agent_capabilities::host::cancelled_on(cancel),
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(json!({
            "source": source_name,
            "document": view.document,
            "writeOnlySet": view.write_only,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Owners {
    ctx: Ctx,
    skills: Key<SkillsCatalog>,
    mcp: Key<McpService>,
    hooks: Key<HooksService>,
    ui: Key<UiExtensions>,
    refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
}

const OWNERS: [(&str, Kind); 4] = [
    ("SkillsCatalog", Kind::Skills),
    ("Mcp", Kind::Mcp),
    ("HooksSettings", Kind::Hooks),
    ("UiExtensions", Kind::Ui),
];

type Refusal = (Kind, String, Option<&'static str>);

type OwnRefusal = (String, &'static str);

struct ContentError {
    detail: String,
    reason: &'static str,
}

fn refused_entries(refusals: &[Refusal]) -> Vec<Value> {
    refusals
        .iter()
        .map(|(kind, error, reason)| match reason {
            Some(reason) => json!({"kind": kind, "error": error, "reason": reason}),
            None => json!({"kind": kind, "error": error}),
        })
        .collect()
}

fn refused(kind: Kind, error: impl std::fmt::Display) -> Refusal {
    (kind, error.to_string(), None)
}

fn refused_content(kind: Kind, error: &ContentError) -> Refusal {
    (kind, error.detail.clone(), Some(error.reason))
}

fn utf8_path(path: &Path) -> Result<String, ContentError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ContentError {
            detail: format!("{}: path is not valid UTF-8", path.display()),
            reason: "the path is not valid UTF-8",
        })
}

fn read_content(path: &Path) -> Result<Value, ContentError> {
    let bytes = std::fs::read(path).map_err(|error| ContentError {
        detail: format!("{}: {error}", path.display()),
        reason: "the file could not be read",
    })?;
    serde_json::from_slice(&bytes).map_err(|error| ContentError {
        detail: format!("{}: {error}", path.display()),
        reason: "the file is not valid JSON",
    })
}

fn skill_issues(issues: Vec<SkillIssue>) -> Option<String> {
    let issues: Vec<String> = issues
        .into_iter()
        .map(|issue| match issue {
            SkillIssue::InvalidManifest { path, reason }
            | SkillIssue::Unreadable { path, reason } => format!("{}: {reason}", path.display()),
            SkillIssue::RootUnreadable { root, reason } => {
                format!("{}: {reason}", root.display())
            }
            SkillIssue::ScanLimitReached { root } => {
                format!("{}: Skill scan limit reached", root.display())
            }
        })
        .collect();
    (!issues.is_empty()).then(|| issues.join("; "))
}

impl Owners {
    pub fn new(
        ctx: Ctx,
        names: &Names<'_>,
        refusals: Arc<Mutex<BTreeMap<(String, Kind), OwnRefusal>>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            ctx,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            ui: names.key()?,
            refusals,
        })
    }

    async fn held(&self, kinds: &[Kind]) -> BTreeSet<String> {
        let mut held = BTreeSet::new();
        if kinds.contains(&Kind::Skills)
            && let Some(catalog) = self.ctx.get_at(&self.skills)
        {
            match catalog.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Skills plugin roots unreadable"),
            }
        }
        if kinds.contains(&Kind::Mcp)
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
        {
            match mcp.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "MCP plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Hooks)
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
        {
            match hooks.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Hooks plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Ui)
            && let Some(ui) = self.ctx.get_at(&self.ui)
        {
            held.extend(ui.plugins());
        }
        held
    }

    async fn register(
        &self,
        plugin: &str,
        dir: &Path,
        manifest: &Manifest,
        kinds: &[Kind],
        outcome: &mut Outcome,
    ) {
        if kinds.contains(&Kind::Ui) {
            match self.ctx.get_at(&self.ui) {
                Some(ui) => {
                    if let Err(error) = ui
                        .register(crate::ui::extensions::RegisterRequest {
                            plugin: plugin.to_owned(),
                            name: manifest.name.clone(),
                            package: manifest.ui.clone(),
                        })
                        .await
                    {
                        outcome.refused.push(refused(Kind::Ui, error));
                    }
                }
                None if manifest.ui.is_some() => outcome.skipped.push(Kind::Ui),
                None => {}
            }
        }
        if kinds.contains(&Kind::Skills) {
            self.clear_refusal(plugin, Kind::Skills);
            match (self.ctx.get_at(&self.skills), &manifest.skills) {
                (None, Some(_)) => outcome.skipped.push(Kind::Skills),
                (None, None) => {}
                (Some(catalog), Some(root)) => match utf8_path(root) {
                    Ok(root) => {
                        let request = SkillRoot {
                            plugin: plugin.into(),
                            root,
                        };
                        match catalog.register(request).await {
                            Ok(issues) => {
                                if let Some(error) = skill_issues(issues) {
                                    outcome.refused.push(refused(Kind::Skills, error));
                                }
                            }
                            Err(error) => outcome.refused.push(refused(Kind::Skills, error)),
                        }
                    }
                    Err(error) => {
                        let _ = catalog
                            .withdraw(PluginRoot {
                                plugin: plugin.into(),
                            })
                            .await;
                        self.keep_refusal(plugin, Kind::Skills, &error);
                        outcome.refused.push(refused_content(Kind::Skills, &error));
                    }
                },
                (Some(catalog), None) => {
                    let request = PluginRoot {
                        plugin: plugin.into(),
                    };
                    if let Err(error) = catalog.withdraw(request).await {
                        tracing::warn!(%plugin, %error, "Skills withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Mcp) {
            self.clear_refusal(plugin, Kind::Mcp);
            match (self.ctx.get_at(&self.mcp), &manifest.mcp) {
                (None, Some(_)) => outcome.skipped.push(Kind::Mcp),
                (None, None) => {}
                (Some(mcp), Some(path)) => {
                    match utf8_path(dir).and_then(|dir| Ok((dir, read_content(path)?))) {
                        Ok((dir, document)) => {
                            if let Err(error) = mcp
                                .register(crate::mcp::RegisterMcpPlugin {
                                    plugin: plugin.into(),
                                    dir,
                                    document,
                                })
                                .await
                            {
                                outcome.refused.push((
                                    Kind::Mcp,
                                    error.to_string(),
                                    error.reason(),
                                ));
                            }
                        }
                        Err(error) => {
                            let _ = mcp
                                .withdraw(crate::mcp::McpPluginRequest {
                                    plugin: plugin.into(),
                                })
                                .await;
                            self.keep_refusal(plugin, Kind::Mcp, &error);
                            outcome.refused.push(refused_content(Kind::Mcp, &error));
                        }
                    }
                }
                (Some(mcp), None) => {
                    if let Err(error) = mcp
                        .withdraw(crate::mcp::McpPluginRequest {
                            plugin: plugin.into(),
                        })
                        .await
                    {
                        tracing::warn!(%plugin, %error, "MCP withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Hooks) {
            self.clear_refusal(plugin, Kind::Hooks);
            match (self.ctx.get_at(&self.hooks), &manifest.hooks) {
                (None, Some(_)) => outcome.skipped.push(Kind::Hooks),
                (None, None) => {}
                (Some(hooks), Some(path)) => {
                    match utf8_path(dir).and_then(|dir| Ok((dir, read_content(path)?))) {
                        Ok((dir, document)) => {
                            if let Err(error) = hooks
                                .register(crate::hooks_settings::RegisterHooksPlugin {
                                    plugin: plugin.into(),
                                    dir,
                                    document,
                                })
                                .await
                            {
                                outcome.refused.push((
                                    Kind::Hooks,
                                    error.to_string(),
                                    error.reason(),
                                ));
                            }
                        }
                        Err(error) => {
                            let _ = hooks
                                .withdraw(crate::hooks_settings::HooksPluginRequest {
                                    plugin: plugin.into(),
                                })
                                .await;
                            self.keep_refusal(plugin, Kind::Hooks, &error);
                            outcome.refused.push(refused_content(Kind::Hooks, &error));
                        }
                    }
                }
                (Some(hooks), None) => {
                    if let Err(error) = hooks
                        .withdraw(crate::hooks_settings::HooksPluginRequest {
                            plugin: plugin.into(),
                        })
                        .await
                    {
                        tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
                    }
                }
            }
        }
    }

    async fn withdraw(&self, plugin: &str, kinds: &[Kind]) -> Result<(), Vec<(Kind, String)>> {
        let mut errors = Vec::new();
        if kinds.contains(&Kind::Ui) {
            if let Some(ui) = self.ctx.get_at(&self.ui) {
                ui.withdraw(crate::ui::extensions::PluginRequest {
                    plugin: plugin.to_owned(),
                })
                .await;
            }
            self.clear_refusal(plugin, Kind::Ui);
        }
        if kinds.contains(&Kind::Skills) {
            match self.ctx.get_at(&self.skills) {
                Some(catalog) => match catalog
                    .withdraw(PluginRoot {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Skills),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "Skills withdrawal refused");
                        errors.push((Kind::Skills, error.to_string()));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Skills),
            }
        }
        if kinds.contains(&Kind::Mcp) {
            match self.ctx.get_at(&self.mcp) {
                Some(mcp) => match mcp
                    .withdraw(crate::mcp::McpPluginRequest {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Mcp),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "MCP withdrawal refused");
                        errors.push((Kind::Mcp, error.to_string()));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Mcp),
            }
        }
        if kinds.contains(&Kind::Hooks) {
            match self.ctx.get_at(&self.hooks) {
                Some(hooks) => match hooks
                    .withdraw(crate::hooks_settings::HooksPluginRequest {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(()) => self.clear_refusal(plugin, Kind::Hooks),
                    Err(error) => {
                        tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
                        errors.push((Kind::Hooks, error.to_string()));
                    }
                },
                None => self.clear_refusal(plugin, Kind::Hooks),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn keep_refusal(&self, plugin: &str, kind: Kind, error: &ContentError) {
        self.refusals.lock().unwrap().insert(
            (plugin.to_owned(), kind),
            (error.detail.clone(), error.reason),
        );
    }

    fn clear_refusal(&self, plugin: &str, kind: Kind) {
        self.refusals
            .lock()
            .unwrap()
            .remove(&(plugin.to_owned(), kind));
    }

    async fn refused(&self, plugin: &str, manifest: &Manifest) -> Vec<Refusal> {
        let mut found = Vec::new();
        if let Some(ui) = self.ctx.get_at(&self.ui)
            && let Some(error) = ui.refusal(crate::ui::extensions::PluginRequest {
                plugin: plugin.to_owned(),
            })
        {
            found.push(refused(Kind::Ui, error));
        }
        if manifest.skills.is_some()
            && let Some(catalog) = self.ctx.get_at(&self.skills)
        {
            let own = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Skills))
                .cloned();
            match own {
                Some((detail, reason)) => found.push((Kind::Skills, detail, Some(reason))),
                None => match catalog
                    .issues(PluginRoot {
                        plugin: plugin.into(),
                    })
                    .await
                {
                    Ok(issues) => {
                        found.extend(skill_issues(issues).map(|e| refused(Kind::Skills, e)))
                    }
                    Err(error) => found.push(refused(Kind::Skills, error)),
                },
            }
        }
        if manifest.mcp.is_some()
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
        {
            let own = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Mcp))
                .cloned();
            match own {
                Some((detail, reason)) => found.push((Kind::Mcp, detail, Some(reason))),
                None => {
                    if let Some((error, reason)) = mcp.refusal(crate::mcp::McpPluginRequest {
                        plugin: plugin.into(),
                    }) {
                        found.push((Kind::Mcp, error, reason));
                    }
                }
            }
        }
        if manifest.hooks.is_some()
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
        {
            let own = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Hooks))
                .cloned();
            match own {
                Some((detail, reason)) => found.push((Kind::Hooks, detail, Some(reason))),
                None => {
                    if let Some(refusal) =
                        hooks.refusal(crate::hooks_settings::HooksPluginRequest {
                            plugin: plugin.into(),
                        })
                    {
                        found.push((Kind::Hooks, refusal.detail, refusal.reason));
                    }
                }
            }
        }
        found
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallParams {
    source: SourceParams,
    id: Option<String>,
    enable: Option<bool>,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SourceParams {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref")]
        reference: Option<String>,
    },
    Optional {
        optional: String,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameParams {
    name: String,
    #[serde(rename = "use")]
    use_: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdParams {
    id: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn decode<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, PluginError> {
    serde_json::from_value(params)
        .map_err(|error| PluginError::new("invalid_params", error.to_string()))
}

pub(crate) const METHODS: [&str; 7] = [
    "plugin.list",
    "plugin.install",
    "plugin.enable",
    "plugin.disable",
    "plugin.reload",
    "plugin.update",
    "plugin.remove",
];

impl Manager {
    fn builtins(&self) -> &BTreeSet<String> {
        self.state
            .builtins
            .get()
            .expect("built-in rows are set before the loader starts")
    }

    fn locked(&self, name: &str) -> bool {
        self.state
            .defaults
            .locked
            .iter()
            .any(|locked| locked == name)
    }

    fn using(&self, record: &Record, name: &str) -> Option<Use> {
        using(record, &self.state.defaults, self.builtins(), name)
    }

    fn shipped(&self, name: &str) -> Option<Use> {
        shipped(&self.state.defaults, self.builtins(), name)
    }

    fn commit<T>(
        &self,
        name: impl Fn(&Record, &T) -> String,
        change: impl FnOnce(&mut Record) -> Result<T, PluginError>,
    ) -> Result<(T, Change), PluginError> {
        let mut record = self.state.record.lock().unwrap();
        let mut next = record.clone();
        let value = change(&mut next)?;
        let name = name(&next, &value);
        let change = Change {
            before: self.using(&record, &name),
            after: self.using(&next, &name),
        };
        next.write(&self.state.record_path).map_err(|error| {
            PluginError::new("acquire_failed", format!("plugins.json: {error}"))
        })?;
        *record = next;
        Ok((value, change))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        progress: Option<&Progress>,
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let phase = |phase: &str| {
            if let Some(progress) = progress {
                progress.send(json!({"phase": phase}));
            }
        };
        match method {
            "plugin.list" => {
                let Empty {} = decode(params)?;
                Ok(self.list().await)
            }
            "plugin.install" => self.install(decode(params)?, &phase, cancel).await,
            "plugin.enable" => self.enable(decode(params)?).await,
            "plugin.disable" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "disable takes no use"));
                };
                self.disable(&name).await
            }
            "plugin.reload" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "reload takes no use"));
                };
                self.reload(&name).await
            }
            "plugin.update" => self.update(decode(params)?, &phase, cancel).await,
            "plugin.remove" => {
                let IdParams {
                    id,
                    reference: None,
                } = decode(params)?
                else {
                    return Err(PluginError::new("invalid_params", "remove takes no ref"));
                };
                self.remove(&id).await
            }
            _ => Err(PluginError::new("unknown_method", method.to_owned())),
        }
    }

    async fn install(
        &self,
        params: InstallParams,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let enable = params.enable.unwrap_or(true);
        if let Some(id) = &params.id {
            acquire::check_id(id)?;
            self.refuse_installed(id)?;
        }
        let _fs = self.state.fs.lock().await;
        phase("fetch");
        let mut placed: Option<PathBuf> = None;
        let result = async {
            let (id, manifest, source, dir) = match params.source {
                SourceParams::Path { path } => {
                    let dir = std::fs::canonicalize(&path).map_err(|error| {
                        PluginError::new("invalid_source", format!("{}: {error}", path.display()))
                    })?;
                    phase("check");
                    let manifest = Manifest::read(&dir)?;
                    let id = self.new_id(params.id.as_deref(), &manifest)?;
                    (id, manifest, Source::Path { path: dir.clone() }, dir)
                }
                SourceParams::Git { git, reference } => {
                    acquire::check_git_url(&git)?;
                    let staging = self.state.dirs.stage()?;
                    let commit = acquire::clone(&git, reference.as_deref(), &staging).await?;
                    phase("check");
                    let manifest = acquire::manifest_of(&staging)?;
                    let id = self.new_id(params.id.as_deref(), &manifest)?;
                    self.dependencies(&manifest, &staging, phase, cancel)
                        .await?;
                    let target = self.state.dirs.acquisition_dir(&id, &commit)?;
                    let dir = staging.place(&self.state.dirs, &target)?;
                    placed = Some(dir.clone());
                    let manifest = Manifest::read(&dir)?;
                    let source = Source::Git {
                        git,
                        reference,
                        commit,
                    };
                    (id, manifest, source, dir)
                }
                SourceParams::Optional { optional } => {
                    let shipped = self.shipped_optional(&optional)?;
                    let staging = self.state.dirs.stage()?;
                    acquire::copy(shipped, &acquire::work_dir(&staging))?;
                    phase("check");
                    let manifest = acquire::manifest_of(&staging)?.require_version()?;
                    if manifest.name != optional {
                        return Err(PluginError::new(
                            "name_changed",
                            format!(
                                "the shipped optional plugin {optional:?} names {:?}",
                                manifest.name
                            ),
                        ));
                    }
                    let id = self.new_id(params.id.as_deref(), &manifest)?;
                    self.dependencies(&manifest, &staging, phase, cancel)
                        .await?;
                    let version = manifest
                        .version
                        .clone()
                        .expect("an optional plugin's manifest names its version");
                    let target = self.state.dirs.acquisition_dir(&id, &version)?;
                    let dir = staging.place(&self.state.dirs, &target)?;
                    placed = Some(dir.clone());
                    let manifest = Manifest::read(&dir)?;
                    (id, manifest, Source::Optional { optional }, dir)
                }
            };
            let version = match &source {
                Source::Optional { .. } => manifest.version.clone(),
                _ => None,
            };
            let entry = Installed {
                id: id.clone(),
                name: manifest.name.clone(),
                source,
                dir,
                kinds: manifest.kinds(),
                version,
            };
            let locked = self.locked(&manifest.name);
            Ok::<_, PluginError>((id, entry, locked))
        }
        .await;
        let (id, entry, locked) = match result {
            Ok(done) => done,
            Err(error) => {
                cleanup_placed(&self.state.dirs, placed);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let name = entry.name.clone();
        let turn_on = enable && !locked;
        let ((), change) = match self.commit(
            |_, ()| name.clone(),
            |record| {
                if record.installed(&id).is_some() {
                    return Err(PluginError::new(
                        "plugin_exists",
                        format!("{id} is installed"),
                    ));
                }
                record.installed.push(entry);
                if turn_on {
                    record.names.insert(
                        name.clone(),
                        Choice {
                            use_: Some(id.clone()),
                            off: false,
                        },
                    );
                }
                Ok(())
            },
        ) {
            Ok(done) => done,
            Err(error) => {
                cleanup_placed(&self.state.dirs, placed);
                return Err(error);
            }
        };
        phase("load");
        let enabled = change.after == Some(Use::Installed(id.clone()));
        let outcome = self.switch_locked(&name, change, true).await;
        let mut reply = outcome.into_map();
        reply.insert("id".into(), json!(id));
        reply.insert("name".into(), json!(name));
        reply.insert("enabled".into(), json!(enabled));
        if locked {
            reply.insert("locked".into(), json!(true));
        }
        Ok(Value::Object(reply))
    }

    fn refuse_installed(&self, id: &str) -> Result<(), PluginError> {
        if self.state.record.lock().unwrap().installed(id).is_some() {
            return Err(PluginError::new(
                "plugin_exists",
                format!("{id} is installed"),
            ));
        }
        Ok(())
    }

    fn new_id(&self, given: Option<&str>, manifest: &Manifest) -> Result<String, PluginError> {
        match given {
            Some(id) => Ok(id.to_owned()),
            None => {
                let id = manifest.name.to_lowercase();
                acquire::check_id(&id)?;
                self.refuse_installed(&id)?;
                Ok(id)
            }
        }
    }

    fn shipped_optional(&self, name: &str) -> Result<&Path, PluginError> {
        self.state
            .defaults
            .optional
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| {
                PluginError::new(
                    "optional_not_found",
                    format!("the default configuration file ships no optional plugin {name:?}"),
                )
            })
    }

    async fn dependencies(
        &self,
        manifest: &Manifest,
        staging: &acquire::Staging,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), PluginError> {
        if manifest.dependencies.is_none() {
            return Ok(());
        }
        phase("dependencies");
        let Some(runtimes) = self.ctx.get_at(&self.runtimes) else {
            return Err(PluginError::new(
                "node_unavailable",
                "RuntimeManager is not part of this host",
            ));
        };
        let work = std::fs::canonicalize(acquire::work_dir(staging))
            .map_err(|error| PluginError::new("acquire_failed", error.to_string()))?;
        runtimes
            .install_packages(&work, cancel)
            .await
            .map_err(packages_error)
    }

    fn known(&self, record: &Record, name: &str) -> bool {
        self.shipped(name).is_some() || record.installed.iter().any(|entry| entry.name == name)
    }

    fn not_found(&self, name: &str) -> PluginError {
        if self.state.defaults.optional.contains_key(name) {
            return PluginError::new(
                "plugin_not_found",
                format!(
                    "no plugin {name:?}; install it with plugin.install {{source: {{optional: {name:?}}}}}"
                ),
            );
        }
        not_found(name)
    }

    async fn enable(&self, params: NameParams) -> Result<Value, PluginError> {
        let NameParams { name, use_ } = params;
        if self.locked(&name) {
            let current = self.shipped(&name).map(|used| used.wire().to_owned());
            if use_.is_some() && use_ != current {
                return Err(PluginError::new(
                    "plugin_locked",
                    format!("{name} is locked"),
                ));
            }
            return Ok(Value::Object(
                self.status_of(&name, self.shipped(&name).as_ref())
                    .into_map(),
            ));
        }
        let _applying = self.state.applying.lock().await;
        let ((), change) = self.commit(
            |_, ()| name.clone(),
            |record| {
                if !self.known(record, &name) {
                    return Err(self.not_found(&name));
                }
                let choice = record.names.entry(name.clone()).or_default();
                if let Some(use_) = &use_ {
                    choice.use_ = Some(use_.clone());
                }
                choice.off = false;
                let choice = choice.clone();
                if self.using(record, &name).is_none() {
                    return Err(match &choice.use_ {
                        Some(use_) => not_found(use_),
                        None => PluginError::new(
                            "plugin_not_found",
                            format!("{name} has no plugin to use: give one with use"),
                        ),
                    });
                }
                if choice == Choice::default() {
                    record.names.remove(&name);
                }
                Ok(())
            },
        )?;
        Ok(Value::Object(
            self.switch_locked(&name, change, true).await.into_map(),
        ))
    }

    fn withdraw_targets(&self, record: &Record, name: &str) -> Vec<String> {
        let mut active_elsewhere = BTreeSet::new();
        for other in names(record, &self.state.defaults, self.builtins()) {
            if other == name {
                continue;
            }
            if let Some(used) = self.using(record, &other)
                && let Some(plugin) = own_id(&other, &used)
            {
                active_elsewhere.insert(plugin.to_owned());
            }
        }
        let mut targets = BTreeSet::new();
        if let Some(used) = self.using(record, name)
            && let Some(plugin) = own_id(name, &used)
        {
            targets.insert(plugin.to_owned());
        }
        if self.state.defaults.plugins.contains_key(name) && !active_elsewhere.contains(name) {
            targets.insert(name.to_owned());
        }
        for entry in record.installed.iter().filter(|entry| entry.name == name) {
            if !active_elsewhere.contains(&entry.id) {
                targets.insert(entry.id.clone());
            }
        }
        targets.into_iter().collect()
    }

    async fn disable(&self, name: &str) -> Result<Value, PluginError> {
        if self.locked(name) {
            return Err(PluginError::new(
                "plugin_locked",
                format!("{name} is locked"),
            ));
        }
        let _applying = self.state.applying.lock().await;
        let targets = {
            let record = self.state.record.lock().unwrap();
            if !self.known(&record, name) {
                return Err(self.not_found(name));
            }
            self.withdraw_targets(&record, name)
        };
        let mut errors = Vec::new();
        for plugin in &targets {
            if let Err(failed) = self.owners.withdraw(plugin, &CONTENT).await {
                errors.extend(failed);
            }
        }
        if !errors.is_empty() {
            return Err(withdraw_error(&errors));
        }
        let ((), _) = self.commit(
            |_, ()| name.to_owned(),
            |record| {
                record.names.entry(name.to_owned()).or_default().off = true;
                Ok(())
            },
        )?;
        self.apply_locked().await;
        Ok(json!({}))
    }

    async fn remove(&self, id: &str) -> Result<Value, PluginError> {
        if id == "builtin" || id == "default" {
            return Err(PluginError::new(
                "not_removable",
                "built-in and default plugins can be turned off, not removed",
            ));
        }
        let _fs = self.state.fs.lock().await;
        let _applying = self.state.applying.lock().await;
        let active = {
            let record = self.state.record.lock().unwrap();
            let entry = record.installed(id).ok_or_else(|| not_found(id))?;
            self.using(&record, &entry.name) == Some(Use::Installed(id.to_owned()))
        };
        if active && let Err(failed) = self.owners.withdraw(id, &CONTENT).await {
            return Err(withdraw_error(&failed));
        }
        let (entry, change) = self.commit(
            |_, entry: &Installed| entry.name.clone(),
            |record| {
                let index = record
                    .installed
                    .iter()
                    .position(|entry| entry.id == id)
                    .ok_or_else(|| not_found(id))?;
                let entry = record.installed.remove(index);
                if let Some(choice) = record.names.get_mut(&entry.name)
                    && choice.use_.as_deref() == Some(id)
                {
                    choice.use_ = None;
                    if self.shipped(&entry.name).is_none() || *choice == Choice::default() {
                        record.names.remove(&entry.name);
                    }
                }
                Ok(entry)
            },
        )?;
        self.switch_locked(&entry.name, change, false).await;
        self.state
            .dirs
            .remove_python_link(&python_package(&entry.id));
        self.state.update_errors.lock().unwrap().remove(&entry.id);
        Ok(json!({}))
    }

    async fn reload(&self, name: &str) -> Result<Value, PluginError> {
        let _applying = self.state.applying.lock().await;
        let used = {
            let record = self.state.record.lock().unwrap();
            if !self.known(&record, name) {
                return Err(self.not_found(name));
            }
            self.using(&record, name)
        };
        let dir = match &used {
            None => {
                return Err(PluginError::new(
                    "plugin_not_found",
                    format!("{name} is off"),
                ));
            }
            Some(Use::Builtin) => {
                return Err(PluginError::new(
                    "not_reloadable",
                    format!("{name} is built in: it needs a rebuild; replace it instead"),
                ));
            }
            Some(used) => {
                let record = self.state.record.lock().unwrap();
                dir_of(&record, &self.state.defaults, name, used)
                    .expect("a used plugin has a directory")
            }
        };
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let plugin = own_id(name, used.as_ref().expect("in use")).expect("not built in");
                let _ = self.owners.withdraw(plugin, &[Kind::Ui]).await;
                return Err(error);
            }
        };
        if manifest.name != name {
            let plugin = own_id(name, used.as_ref().expect("in use")).expect("not built in");
            let _ = self.owners.withdraw(plugin, &[Kind::Ui]).await;
            return Err(PluginError::new(
                "name_changed",
                format!(
                    "the manifest now names {:?}; install it again",
                    manifest.name
                ),
            ));
        }
        if let Some(Use::Installed(id)) = &used {
            let kinds = manifest.kinds();
            let id = id.clone();
            self.commit(
                |_, ()| name.to_owned(),
                |record| {
                    if let Some(entry) = record.installed.iter_mut().find(|entry| entry.id == id) {
                        entry.kinds = kinds;
                    }
                    Ok(())
                },
            )?;
        }
        let mut outcome = Outcome::default();
        let plugin = own_id(name, used.as_ref().expect("in use")).expect("not a built-in");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        let row = row_id(name);
        match &manifest.code {
            None => self.apply_locked().await,
            Some(code)
                if !missing_instance_names(
                    self.state.catalog.get().expect("set at startup"),
                    code,
                )
                .is_empty() =>
            {
                outcome.restart_required = true;
            }
            Some(code) => {
                let current = self.loader.get(&row);
                let module = module(
                    name,
                    own_id(name, used.as_ref().expect("in use")).expect("not a built-in"),
                    &dir,
                    code,
                );
                let same = current.as_ref().is_some_and(|entry| {
                    entry.options["name"] == json!(module)
                        && entry.options.get("inject").cloned().unwrap_or(json!([]))
                            == json!(code.inject)
                        && entry.options.get("config")
                            == Some(&self.state.config_of(name, &code.config))
                });
                if same {
                    if code.isolated {
                        let iso =
                            crate::plugin_manager::session_typescript::isolated_node_row(name);
                        if let Err(error) = self.loader.reload(&iso).await {
                            tracing::warn!(%iso, %error, "isolated plugin runtime reload refused");
                        }
                    } else if let Err(error) = self.loader.reload(&row).await {
                        tracing::warn!(%row, %error, "plugin reload refused");
                    }
                } else {
                    self.apply_locked().await;
                }
            }
        }
        if let Some(code) = &manifest.code {
            outcome.status = Some(self.code_status(name, code));
        }
        Ok(Value::Object(outcome.into_map()))
    }

    async fn update(
        &self,
        params: IdParams,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let IdParams { id, reference } = params;
        let entry = self
            .state
            .record
            .lock()
            .unwrap()
            .installed(&id)
            .cloned()
            .ok_or_else(|| not_found(&id))?;
        let _fs = self.state.fs.lock().await;
        match entry.source.clone() {
            Source::Path { .. } => Err(PluginError::new(
                "not_updatable",
                format!("{id} is a local directory: reload it"),
            )),
            Source::Git { .. } => self.update_git(entry, reference, phase, cancel).await,
            Source::Optional { optional } => {
                self.update_optional(entry, optional, phase, cancel).await
            }
        }
    }

    async fn update_git(
        &self,
        entry: Installed,
        reference: Option<String>,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let Source::Git {
            git,
            reference: recorded,
            commit: old,
        } = &entry.source
        else {
            unreachable!("a Git source");
        };
        let reference = reference.or_else(|| recorded.clone());
        phase("fetch");
        let staging = self.state.dirs.stage()?;
        let commit = acquire::clone(git, reference.as_deref(), &staging).await?;
        if &commit == old {
            if &reference != recorded {
                let _applying = self.state.applying.lock().await;
                self.commit(
                    |_, ()| entry.name.clone(),
                    |record| {
                        if let Some(Installed {
                            source:
                                Source::Git {
                                    reference: stored, ..
                                },
                            ..
                        }) = record.installed.iter_mut().find(|current| current.id == id)
                        {
                            stored.clone_from(&reference);
                        }
                        Ok(())
                    },
                )?;
            }
            return Ok(json!({"commit": commit}));
        }
        phase("check");
        let manifest = acquire::manifest_of(&staging)?;
        if manifest.name != entry.name {
            return Err(PluginError::new(
                "name_changed",
                format!("the new commit names {:?}; install it again", manifest.name),
            ));
        }
        self.dependencies(&manifest, &staging, phase, cancel)
            .await?;
        let target = self.state.dirs.acquisition_dir(&id, &commit)?;
        let dir = staging.place(&self.state.dirs, &target)?;
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let committed = self.commit(
            |_, ()| entry.name.clone(),
            |record| {
                let current = record
                    .installed
                    .iter_mut()
                    .find(|current| current.id == id)
                    .ok_or_else(|| not_found(&id))?;
                current.source = Source::Git {
                    git: git.clone(),
                    reference: reference.clone(),
                    commit: commit.clone(),
                };
                current.dir = dir.clone();
                current.kinds = manifest.kinds();
                Ok(())
            },
        );
        let ((), change) = match committed {
            Ok(done) => done,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        phase("load");
        let mut reply = Map::new();
        if change.after == Some(Use::Installed(id.clone())) {
            reply = self
                .switch_locked(&entry.name, change, true)
                .await
                .into_map();
        }
        reply.insert("commit".into(), json!(commit));
        Ok(Value::Object(reply))
    }

    async fn update_optional(
        &self,
        entry: Installed,
        optional: String,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let result = self
            .update_optional_copy(entry, optional, phase, cancel)
            .await;
        let mut errors = self.state.update_errors.lock().unwrap();
        match &result {
            Ok(_) => {
                errors.remove(&id);
            }
            Err(_) if cancel.is_cancelled() => {}
            Err(error) => {
                errors.insert(id, error.clone());
            }
        }
        result
    }

    async fn update_optional_copy(
        &self,
        entry: Installed,
        optional: String,
        phase: &(dyn Fn(&str) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Value, PluginError> {
        let id = entry.id.clone();
        let shipped = self.shipped_optional(&optional)?;
        phase("fetch");
        let staging = self.state.dirs.stage()?;
        acquire::copy(shipped, &acquire::work_dir(&staging))?;
        phase("check");
        let manifest = acquire::manifest_of(&staging)?.require_version()?;
        if manifest.name != entry.name {
            return Err(PluginError::new(
                "name_changed",
                format!(
                    "the shipped plugin names {:?}; install it again",
                    manifest.name
                ),
            ));
        }
        self.dependencies(&manifest, &staging, phase, cancel)
            .await?;
        let version = manifest
            .version
            .clone()
            .expect("an optional plugin's manifest names its version");
        let target = self.state.dirs.acquisition_dir(&id, &version)?;
        let dir = staging.place(&self.state.dirs, &target)?;
        let manifest = match Manifest::read(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        let _applying = self.state.applying.lock().await;
        let committed = self.commit(
            |_, ()| entry.name.clone(),
            |record| {
                let current = record
                    .installed
                    .iter_mut()
                    .find(|current| current.id == id)
                    .ok_or_else(|| not_found(&id))?;
                current.source = Source::Optional {
                    optional: optional.clone(),
                };
                current.dir = dir.clone();
                current.kinds = manifest.kinds();
                current.version = Some(version.clone());
                Ok(())
            },
        );
        let ((), change) = match committed {
            Ok(done) => done,
            Err(error) => {
                let _ = self.state.dirs.delete(&dir);
                return Err(error);
            }
        };
        phase("load");
        let mut reply = Map::new();
        if change.after == Some(Use::Installed(id.clone())) {
            reply = self
                .switch_locked(&entry.name, change, true)
                .await
                .into_map();
        }
        reply.insert("version".into(), json!(version));
        Ok(Value::Object(reply))
    }

    async fn reacquire_optional(&self, cancel: &CancellationToken) {
        tokio::select! {
            () = self.state.after_content_start() => {}
            () = cancel.cancelled() => return,
        }
        let installed: Vec<Installed> = self.state.record.lock().unwrap().installed.clone();
        for entry in installed {
            if cancel.is_cancelled() {
                return;
            }
            let Source::Optional { optional } = &entry.source else {
                continue;
            };
            let Some(shipped) = self.state.defaults.optional.get(optional).cloned() else {
                continue;
            };
            if !self.optional_version_differs(&entry, &shipped) {
                continue;
            }
            let _fs = self.state.fs.lock().await;
            if cancel.is_cancelled() {
                return;
            }
            let current = self
                .state
                .record
                .lock()
                .unwrap()
                .installed(&entry.id)
                .cloned();
            let Some(current) = current else {
                continue;
            };
            let Source::Optional { optional } = current.source.clone() else {
                continue;
            };
            let Some(shipped) = self.state.defaults.optional.get(&optional).cloned() else {
                continue;
            };
            if !self.optional_version_differs(&current, &shipped) {
                continue;
            }
            if let Err(error) = self
                .update_optional(current, optional, &(|_: &str| {}), cancel)
                .await
            {
                tracing::warn!(plugin = %entry.id, %error, "optional plugin re-acquisition failed");
            }
        }
    }

    fn optional_version_differs(&self, entry: &Installed, shipped: &Path) -> bool {
        let shipped = match std::fs::canonicalize(shipped) {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    %error,
                    "optional plugin re-acquisition skipped: the shipped directory cannot be read"
                );
                return false;
            }
        };
        let manifest = match Manifest::read(&shipped) {
            Ok(manifest) => manifest,
            Err(error) => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    %error,
                    "optional plugin re-acquisition skipped: the shipped manifest cannot be read"
                );
                return false;
            }
        };
        match manifest.version {
            Some(version) => Some(&version) != entry.version.as_ref(),
            None => {
                tracing::warn!(
                    plugin = %entry.id,
                    path = %shipped.display(),
                    "optional plugin re-acquisition skipped: the shipped manifest names no version"
                );
                false
            }
        }
    }

    async fn apply_locked(&self) {
        let record = self.state.record.lock().unwrap().clone();
        let (patches, _, unreadable) = self.state.derive(&record);
        let mut layers = self.loader.layers();
        match layers.iter_mut().find(|layer| layer.name == LAYER) {
            Some(layer) => layer.patches = patches,
            None => layers.push(rutis_loader::Layer::new(LAYER, patches)),
        }
        if let Err(error) = self.loader.reconcile(layers, None).await {
            tracing::warn!(%error, "plugin layer reconcile refused");
        }
        for plugin in unreadable {
            let _ = self.owners.withdraw(&plugin, &CONTENT).await;
        }
    }

    async fn switch_locked(&self, name: &str, change: Change, request_runtime: bool) -> Outcome {
        self.apply_locked().await;
        let before = change.before.as_ref().and_then(|used| own_id(name, used));
        let after = change.after.as_ref().and_then(|used| own_id(name, used));
        if let Some(before) = before
            && Some(before) != after
        {
            let _ = self.owners.withdraw(before, &CONTENT).await;
        }
        if change.after.is_some()
            && let Some((_, kind)) = OWNERS.iter().find(|(owner, _)| *owner == name)
        {
            self.state.reconcile_content(&self.owners, &[*kind]).await;
        }
        let used = change.after.as_ref();
        let Some(used @ (Use::Default | Use::Installed(_))) = used else {
            return self.status_of(name, used);
        };
        let dir = {
            let record = self.state.record.lock().unwrap();
            dir_of(&record, &self.state.defaults, name, used)
        };
        let manifest = match dir.as_deref().map(Manifest::read) {
            Some(Ok(manifest)) => manifest,
            Some(Err(error)) => {
                return Outcome {
                    status: Some(json!({"status": "failed", "error": error.to_string()})),
                    ..Default::default()
                };
            }
            None => return Outcome::default(),
        };
        let mut outcome = Outcome::default();
        let plugin = own_id(name, used).expect("not a built-in");
        let dir = dir.expect("a used plugin has a directory");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        if let Some(code) = &manifest.code {
            if request_runtime && let Some(runtimes) = self.ctx.get_at(&self.runtimes) {
                let runtime = if is_python(code) {
                    crate::plugin_manager::runtime_manager::Kind::Python
                } else {
                    crate::plugin_manager::runtime_manager::Kind::Node
                };
                if let Err(error) = runtimes.install(runtime) {
                    tracing::warn!(%error, "the runtime configuration did not read");
                }
            }
            if missing_instance_names(self.state.catalog.get().expect("set at startup"), code)
                .is_empty()
            {
                outcome.status = Some(self.code_status(name, code));
            } else {
                outcome.restart_required = true;
            }
        }
        outcome
    }

    fn status_of(&self, name: &str, used: Option<&Use>) -> Outcome {
        let row = match used {
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
            None => return Outcome::default(),
        };
        Outcome {
            status: Some(self.status(&row)),
            ..Default::default()
        }
    }

    fn status(&self, row: &str) -> Value {
        let Some(entry) = self.loader.get(row) else {
            return json!({"status": "failed", "error": "the row is not loaded"});
        };
        status_value(&self.loader, &entry)
    }

    fn code_status(&self, name: &str, code: &record::Code) -> Value {
        let row = row_id(name);
        let status = self.status(&row);
        if !code.isolated || status["status"] == "running" {
            return status;
        }
        let iso = crate::plugin_manager::session_typescript::isolated_node_row(name);
        if let Some(runtime) = self
            .ctx
            .get_at(&crate::plugin_manager::session_typescript::RuntimeStatus::key(&iso))
            && let crate::plugin_manager::session_typescript::RuntimeState::Down(why) =
                runtime.state()
        {
            return json!({"status": "failed", "error": why});
        }
        if let Some(iso_entry) = self.loader.get(&iso)
            && !matches!(
                iso_entry.status,
                EntryStatus::Running(rutis::host::Snapshot {
                    state: rutis::host::FiberState::Active,
                    ..
                })
            )
        {
            return status_value(&self.loader, &iso_entry);
        }
        status
    }

    pub(crate) fn sources(
        &self,
        name: &str,
    ) -> Result<(Option<Arc<Settings>>, Vec<crate::settings::DeclaredSource>), PluginError> {
        let record = self.state.record.lock().unwrap().clone();
        if !names(&record, &self.state.defaults, self.builtins()).contains(name) {
            return Err(not_found(name));
        }
        let row = match self.using(&record, name) {
            None => return Ok((None, Vec::new())),
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
        };
        let Some(settings) = self.ctx.get_at(&self.settings) else {
            return Ok((None, Vec::new()));
        };
        let sources = self
            .loader
            .get(&row)
            .and_then(|entry| entry.view)
            .map(|view| {
                settings.declared_sources(crate::settings::DeclaredSources {
                    instance: Some(view.instance().to_string()),
                })
            })
            .unwrap_or_default();
        Ok((Some(settings), sources))
    }

    async fn list(&self) -> Value {
        let record = self.state.record.lock().unwrap().clone();
        let mut items = Vec::new();
        for name in names(&record, &self.state.defaults, self.builtins()) {
            let optional = self.state.defaults.optional.contains_key(&name)
                || record.installed.iter().any(|entry| {
                    entry.name == name && matches!(entry.source, Source::Optional { .. })
                });
            if optional && !record.installed.iter().any(|entry| entry.name == name) {
                items.push(json!({
                    "name": name,
                    "use": null,
                    "off": true,
                    "locked": self.locked(&name),
                    "candidates": [],
                    "optional": true,
                }));
                continue;
            }
            items.push({
                let choice = record.names.get(&name).cloned().unwrap_or_default();
                let used = self.using(&record, &name);
                let mut candidates = Vec::new();
                if self.builtins().contains(&name) {
                    candidates.push(json!({"id": "builtin", "kinds": ["code"]}));
                }
                if let Some(dir) = self.state.defaults.plugins.get(&name) {
                    let kinds = Manifest::read(dir).map(|m| m.kinds()).unwrap_or_default();
                    candidates.push(json!({"id": "default", "kinds": kinds}));
                }
                for entry in record.installed.iter().filter(|entry| entry.name == name) {
                    candidates.push(
                        json!({"id": entry.id, "source": entry.source, "kinds": entry.kinds}),
                    );
                }
                let mut item = json!({
                    "name": name,
                    "use": used.as_ref().map(Use::wire),
                    "off": choice.off && !self.locked(&name),
                    "locked": self.locked(&name),
                    "candidates": candidates,
                });
                let fields = item.as_object_mut().unwrap();
                if optional {
                    fields.insert("optional".into(), json!(true));
                }
                let update_entry = match &used {
                    Some(Use::Installed(id)) => record
                        .installed(id)
                        .filter(|entry| matches!(entry.source, Source::Optional { .. })),
                    _ => None,
                }
                .or_else(|| {
                    record.installed.iter().rev().find(|entry| {
                        entry.name == name && matches!(entry.source, Source::Optional { .. })
                    })
                });
                if let Some(entry) = update_entry
                    && let Source::Optional {
                        optional: shipped_name,
                    } = &entry.source
                    && let Some(dir) = self.state.defaults.optional.get(shipped_name)
                    && let Ok(dir) = std::fs::canonicalize(dir)
                    && let Ok(manifest) = Manifest::read(&dir)
                    && let Some(version) = manifest.version
                    && Some(&version) != entry.version.as_ref()
                {
                    let mut update = json!({"version": version});
                    if let Some(error) = self
                        .state
                        .update_errors
                        .lock()
                        .unwrap()
                        .get(entry.id.as_str())
                    {
                        update["error"] = json!(error.message);
                        update["reason"] = json!(error.code);
                    }
                    fields.insert("update".into(), update);
                }
                match &used {
                    None if choice.off => {
                        fields.insert("status".into(), json!("off"));
                    }
                    None => {}
                    Some(Use::Builtin) => fields.extend(object(self.status(&name))),
                    Some(used) => {
                        match dir_of(&record, &self.state.defaults, &name, used)
                            .map(|dir| Manifest::read(&dir))
                        {
                            Some(Ok(manifest)) => {
                                if let Some(code) = &manifest.code {
                                    fields.extend(object(self.code_status(&name, code)));
                                }
                                let plugin = own_id(&name, used).expect("not a built-in");
                                let refused = self.owners.refused(plugin, &manifest).await;
                                if !refused.is_empty() {
                                    fields
                                        .insert("refused".into(), json!(refused_entries(&refused)));
                                }
                            }
                            Some(Err(error)) => {
                                fields.insert("status".into(), json!("failed"));
                                fields.insert("error".into(), json!(error.to_string()));
                            }
                            None => {}
                        }
                    }
                }
                item
            });
        }
        Value::Array(items)
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

const CONTENT: [Kind; 4] = [Kind::Skills, Kind::Mcp, Kind::Hooks, Kind::Ui];

fn unresolved_message(error: &LoaderError) -> String {
    match error {
        LoaderError::OutsideInstance { name, group } => format!(
            "{error}: dim-plugin.json code.entry runs in \"process\" scope while {name:?} belongs to \"{group}\" scope; inject \"partRegistry\" in code.inject and call partRegistry.registerDefinition(\"{group}\", ...)"
        ),
        _ => error.to_string(),
    }
}

fn status_value(loader: &Loader, entry: &EntryInfo) -> Value {
    let pending = || {
        let waiting: Vec<_> = loader
            .waits(entry)
            .into_iter()
            .map(|wait| wait.service)
            .collect();
        json!({"status": "pending", "waitingFor": waiting})
    };
    match &entry.status {
        EntryStatus::Disabled => json!({"status": "off"}),
        EntryStatus::Inactive => pending(),
        EntryStatus::Unresolved(error) => {
            json!({"status": "failed", "error": unresolved_message(error)})
        }
        EntryStatus::Running(snapshot) => match snapshot.state {
            rutis::host::FiberState::Active => json!({"status": "running"}),
            rutis::host::FiberState::Failed => json!({
                "status": "failed",
                "error": snapshot.error.as_ref().map(|e| e.to_string()),
            }),
            _ => pending(),
        },
        EntryStatus::Stopped => json!({"status": "stopped"}),
        _ => json!({"status": "unknown"}),
    }
}

pub(crate) struct PluginManagerPlugin {
    state: Arc<State>,
    plugin_tools: bool,
    loader: Key<Loader>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    skills: Key<SkillsCatalog>,
    mcp: Key<McpService>,
    hooks: Key<HooksService>,
    ui: Key<UiExtensions>,
    runtimes: Key<crate::plugin_manager::runtime_manager::RuntimeService>,
    settings: Key<Settings>,
}

impl PluginManagerPlugin {
    pub fn new(names: &Names<'_>, state: Arc<State>, plugin_tools: bool) -> rutis::Result<Self> {
        Ok(Self {
            state,
            plugin_tools,
            loader: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            ui: names.key()?,
            runtimes: names.key()?,
            settings: names.key()?,
        })
    }
}

impl DynPlugin for PluginManagerPlugin {
    fn name(&self) -> &str {
        "PluginManager"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.loader.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let manager = Manager {
                state: self.state.clone(),
                loader: ctx.require_at(&self.loader)?,
                owners: Owners {
                    ctx: ctx.clone(),
                    skills: self.skills.clone(),
                    mcp: self.mcp.clone(),
                    hooks: self.hooks.clone(),
                    ui: self.ui.clone(),
                    refusals: self.state.refusals.clone(),
                },
                ctx: ctx.clone(),
                runtimes: self.runtimes.clone(),
                settings: self.settings.clone(),
            };
            let methods = ctx.require_at(&self.methods)?;
            let handler = manager.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "plugin",
                METHODS
                    .iter()
                    .map(|name| MethodDecl {
                        progress: matches!(*name, "plugin.install" | "plugin.update"),
                        ..MethodDecl::new(name, *name != "plugin.list", Interruption::Report)
                    })
                    .collect(),
                Arc::new(move |call, stopping, progress| {
                    let MethodCall { method, params, .. } = call;
                    let manager = handler.clone();
                    Box::pin(async move {
                        manager
                            .call(&method, params, Some(&progress), &stopping)
                            .await
                            .map(|value| management::reply(&method, value))
                            .map_err(management::error)
                    })
                }),
            )?;
            let background = manager.clone();
            if self.plugin_tools {
                let parts = ctx.require_at(&self.parts)?;
                let operations = Arc::new(PluginOperations::new(manager.clone()));
                let withdrawn = operations.clone();
                ctx.effect(move || async move {
                    withdrawn.withdraw();
                    Ok(())
                })?;
                ctx.provide_as::<PluginOperations>(operations)?;
                parts.register(ctx, PartScope::Session, "PluginTools", move |mount| {
                    Ok(Some(Box::new(tools::PluginTools::new(mount.names)?)))
                })?;
            }
            if !self.state.reacquire_started.swap(true, Ordering::AcqRel) {
                let cancel = ctx.cancellation_token();
                tokio::spawn(async move {
                    background.reacquire_optional(&cancel).await;
                });
            }
            Ok(Effect::Done)
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use dim_agent_capabilities::file_storage::FileStoragePlugin;
    use dim_agent_capabilities::host::CredentialVariables;
    use dim_agent_capabilities::host_platform::{HostFacts, HostPlatform, ShellStatus};
    use dim_agent_runtime::{Modules, wait_active};
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::time::Duration;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_utf8_plugin_paths_are_refused_without_registering_mangled_roots() {
        let home = std::env::temp_dir().join(format!("plugin-non-utf8-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let valid_dir = home.join("valid-kit");
        let valid_skills = valid_dir.join("skills");
        std::fs::create_dir_all(valid_skills.join("review")).unwrap();
        std::fs::write(
            valid_skills.join("review/SKILL.md"),
            "---\nname: review\ndescription: Review\n---\nReview.",
        )
        .unwrap();
        let mcp_file = valid_dir.join("mcp.json");
        std::fs::write(
            &mcp_file,
            json!({"mcpServers": {"docs": {"command": "echo"}}}).to_string(),
        )
        .unwrap();
        let hooks_file = valid_dir.join("hooks.json");
        std::fs::write(
            &hooks_file,
            json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}})
                .to_string(),
        )
        .unwrap();

        let root = Ctx::root().unwrap();
        let catalog = crate::catalog();
        let names = Names::check(&catalog, &[], None);
        root.provide_as::<dim_agent_runtime::PartRegistry>(Arc::new(
            dim_agent_runtime::PartRegistry::default(),
        ))
        .unwrap();
        root.provide(CredentialVariables::new(Arc::new(BTreeSet::<String>::new)))
            .unwrap();
        let platform = HostPlatform::from_facts(
            HostFacts::from_process(ShellStatus::Unavailable {
                code: "test",
                reason: "test".into(),
            })
            .unwrap()
            .with_home(home.clone()),
        )
        .unwrap();
        root.provide_as::<HostPlatform>(Arc::new(platform)).unwrap();
        let mut builtins = Modules::new();
        let publication_name =
            crate::mcp::McpPublication::register(&mut builtins, &catalog).unwrap();
        let loader_plugin = rutis_loader::LoaderPlugin::new(builtins, Default::default());
        let loader = loader_plugin.handle();
        let loader_view = root.plugin(loader_plugin);
        let stop = CancellationToken::new();
        wait_active(&root, &[loader_view], Duration::from_secs(5), &stop)
            .await
            .unwrap();
        loader
            .reconcile(
                vec![rutis_loader::Layer::new(
                    "assembly",
                    vec![rutis_loader::Patch {
                        insert: Some(vec![json!({
                            "id": publication_name,
                            "name": publication_name
                        })]),
                        ..Default::default()
                    }],
                )],
                None,
            )
            .await
            .unwrap();
        let views = [
            root.plugin(FileStoragePlugin::new(vec![home.clone()])),
            root.plugin(crate::settings::SettingsPlugin::new(&names, 0, vec![0]).unwrap()),
            root.plugin(crate::methods::ManagementMethodsPlugin::typed(&catalog).unwrap()),
            root.plugin(crate::skills_management::SkillsCatalogPlugin::new(&names).unwrap()),
            root.plugin(crate::mcp::McpPlugin::new(&names, 0).unwrap()),
            root.plugin(
                crate::hooks_settings::HooksSettingsPlugin::new(&names, Some(home.clone()))
                    .unwrap(),
            ),
        ];
        wait_active(&root, &views, Duration::from_secs(5), &stop)
            .await
            .unwrap();

        let owners = Owners::new(root.clone(), &names, Arc::default()).unwrap();
        let skills = root.get::<SkillsCatalog>().unwrap();
        let mcp = root.get::<McpService>().unwrap();
        let hooks = root.get::<HooksService>().unwrap();
        let all = [Kind::Skills, Kind::Mcp, Kind::Hooks];

        let valid_manifest = Manifest {
            name: "kit".into(),
            version: None,
            dependencies: None,
            code: None,
            skills: Some(valid_skills.clone()),
            mcp: Some(mcp_file.clone()),
            hooks: Some(hooks_file.clone()),
            ui: None,
        };
        let mut outcome = Outcome::default();
        owners
            .register("kit", &valid_dir, &valid_manifest, &all, &mut outcome)
            .await;
        assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
        assert_eq!(skills.plugins().await.unwrap(), ["kit"]);
        assert_eq!(mcp.plugins().await.unwrap(), ["kit"]);
        assert_eq!(hooks.plugins().await.unwrap(), ["kit"]);

        let non_utf8_dir = home.join(OsString::from_vec(b"plugin-\xff".to_vec()));
        let non_utf8_skills = home.join(OsString::from_vec(b"skills-\xff".to_vec()));
        let invalid_manifest = Manifest {
            name: "kit".into(),
            version: None,
            dependencies: None,
            code: None,
            skills: Some(non_utf8_skills),
            mcp: Some(mcp_file),
            hooks: Some(hooks_file),
            ui: None,
        };
        let mut rejected = Outcome::default();
        owners
            .register("kit", &non_utf8_dir, &invalid_manifest, &all, &mut rejected)
            .await;
        let refused_kinds: Vec<(Kind, Option<&'static str>)> = rejected
            .refused
            .iter()
            .map(|(kind, _, reason)| (*kind, *reason))
            .collect();
        assert_eq!(
            refused_kinds,
            vec![
                (Kind::Skills, Some("the path is not valid UTF-8")),
                (Kind::Mcp, Some("the path is not valid UTF-8")),
                (Kind::Hooks, Some("the path is not valid UTF-8")),
            ]
        );
        assert!(
            skills.plugins().await.unwrap().is_empty(),
            "non-UTF-8 skills root must withdraw prior registration instead of registering a mangled path"
        );
        assert!(
            mcp.plugins().await.unwrap().is_empty(),
            "non-UTF-8 MCP dir must withdraw prior registration instead of registering a mangled path"
        );
        assert!(
            hooks.plugins().await.unwrap().is_empty(),
            "non-UTF-8 hooks dir must withdraw prior registration instead of registering a mangled path"
        );
        let reported: Vec<(Kind, Option<&'static str>)> = owners
            .refused("kit", &invalid_manifest)
            .await
            .into_iter()
            .map(|(kind, _, reason)| (kind, reason))
            .collect();
        assert_eq!(reported, refused_kinds);

        stop.cancel();
        root.shutdown().await.unwrap();
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn outside_instance_diagnostic_explains_part_registry_registration() {
        let message = unresolved_message(&LoaderError::OutsideInstance {
            name: "toolRegistry".into(),
            group: "session".into(),
        });
        assert!(message.contains("\"process\" scope"), "{message}");
        assert!(message.contains("\"toolRegistry\""), "{message}");
        assert!(message.contains("\"session\" scope"), "{message}");
        assert!(message.contains("\"partRegistry\""), "{message}");
        assert!(
            message.contains("partRegistry.registerDefinition(\"session\", ...)"),
            "{message}"
        );
    }
}
