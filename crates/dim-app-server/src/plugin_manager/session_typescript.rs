use crate::{Result, ServerError, methods::ManagementMethods};
use dim_agent_capabilities::{
    methods::SessionMethods, prompt::guide::GuideEntries, tool_registry::ToolRegistry,
};
use dim_agent_runtime::{AgentBuilder, BRANCH_GROUP, PartRegistry, SESSION_GROUP, names::name_of};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, Key, PluginFactory, TypeKey};
use rutis::{Ctx, Error};
use rutis_bridge::{
    PeerId, Session,
    pipe::Processes,
    runtime::{Launcher, Stdio},
};
use rutis_loader::resolve::Resolved;
use rutis_loader::runtime::SessionResolver;
use rutis_loader::{LoaderError, Resolver, ServiceCatalog};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::BufRead,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

fn crossing_instance_names() -> [(String, &'static str); 18] {
    [
        (
            name_of::<crate::ui::extensions::UiResources>(),
            SESSION_GROUP,
        ),
        (name_of::<crate::mcp::McpSession>(), SESSION_GROUP),
        (
            name_of::<dim_agent_capabilities::timeline_tree::TimelineTree>(),
            SESSION_GROUP,
        ),
        (
            name_of::<dim_agent_runtime::SessionLifecycle>(),
            SESSION_GROUP,
        ),
        (name_of::<dim_agent_runtime::SessionLoader>(), SESSION_GROUP),
        (name_of::<dim_agent_runtime::Dispatcher>(), BRANCH_GROUP),
        (
            name_of::<dim_agent_runtime::BranchLifecycle>(),
            BRANCH_GROUP,
        ),
        (name_of::<dim_agent_runtime::Timeline>(), BRANCH_GROUP),
        (
            name_of::<dim_agent_runtime::TimelineContext>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::agent_loop::AgentLoop>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::model_provider::ModelProvider>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::workspace_tools::background::BackgroundExec>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::host::ToolHost>(),
            SESSION_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::permission::approval::Approval>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::permission::Permission>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::permission::PermissionRules>(),
            SESSION_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::agent_loop::input_queue::InputQueue>(),
            BRANCH_GROUP,
        ),
        (
            name_of::<dim_agent_capabilities::agent_loop::wait::Wait>(),
            BRANCH_GROUP,
        ),
    ]
}

pub fn share_names(catalog: &mut ServiceCatalog) {
    for (name, group) in crossing_instance_names() {
        catalog.register_shared_instance(name, group);
    }
    catalog
        .register_shared_instance("submitChecks", SESSION_GROUP)
        .register_shared_instance(name_of::<ToolRegistry>(), SESSION_GROUP)
        .register_shared_instance(name_of::<SessionMethods>(), SESSION_GROUP)
        .register_shared_instance(name_of::<GuideEntries>(), SESSION_GROUP)
        .register_shared_instance(name_of::<dim_agent_runtime::SessionScope>(), SESSION_GROUP)
        .register_shared(name_of::<ManagementMethods>())
        .register_shared(name_of::<PartRegistry>());
}

#[derive(Clone, Debug)]
pub struct SessionTypeScriptConfig {
    pub node: PathBuf,
    pub js_runtime: PathBuf,
    pub anchor: PathBuf,
    pub python: Option<PythonConfig>,
    pub acquire: Option<Arc<crate::plugin_manager::runtime_manager::Runtimes>>,
    pub rows: Vec<Value>,
}

impl SessionTypeScriptConfig {
    pub fn acquired(
        home: &std::path::Path,
        runtimes: Arc<crate::plugin_manager::runtime_manager::Runtimes>,
        rows: Vec<Value>,
    ) -> Self {
        use crate::plugin_manager::runtime_manager::Kind;
        let python = runtimes.plan(Kind::Python);
        Self {
            node: runtimes.plan(Kind::Node).interpreter.clone(),
            js_runtime: runtimes.js_runtime(),
            anchor: runtimes.anchor(),
            python: Some(PythonConfig {
                interpreter: python.interpreter.clone(),
                project: home.join("plugins").join(".python"),
                packages: python.packages.clone(),
            }),
            acquire: Some(runtimes),
            rows,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PythonConfig {
    pub interpreter: PathBuf,
    pub project: PathBuf,
    pub packages: Option<PathBuf>,
}

pub struct LaunchCommand {
    launcher: Launcher,
    anchor: PathBuf,
    status: Arc<RuntimeStatus>,
}

impl LaunchCommand {
    pub(crate) fn status(&self) -> Arc<RuntimeStatus> {
        self.status.clone()
    }
}

#[derive(Clone)]
pub(crate) struct ForeignRuntime {
    pub row: &'static str,
    pub command: Key<LaunchCommand>,
    pub launch: Arc<LaunchCommand>,
}

pub(crate) struct Parts {
    pub node: ForeignRuntime,
    pub python: Option<ForeignRuntime>,
    snapshots: HashMap<String, Map<String, Value>>,
    pub rows: Vec<Value>,
}

impl Parts {
    pub fn new(config: &SessionTypeScriptConfig, builder: &mut AgentBuilder) -> Result<Self> {
        let invalid = |message: &str| ServerError::Configuration(message.into());
        if [&config.node, &config.js_runtime, &config.anchor]
            .into_iter()
            .chain(
                config
                    .python
                    .iter()
                    .flat_map(|python| [&python.interpreter, &python.project]),
            )
            .any(|path| !path.is_absolute())
        {
            return Err(invalid("plugin runtime paths must be absolute"));
        }
        let mut ids = HashSet::new();
        let mut snapshots = HashMap::new();
        let mut rows = Vec::new();
        share_names(builder.catalog_mut());
        for row in &config.rows {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| invalid("TypeScript row requires id"))?;
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| invalid("TypeScript row requires name"))?;
            if !ids.insert(id) {
                return Err(invalid("duplicate TypeScript row id"));
            }
            if name.starts_with("py:") && config.python.is_none() {
                return Err(invalid("a py: row needs the Python runtime"));
            }
            if !matches!(row.get("disabled"), None | Some(Value::Bool(_))) {
                return Err(invalid("row disabled must be boolean"));
            }
            if row.get("group").is_some() {
                return Err(invalid(
                    "a plugin row is a process row and has no group: its plugin registers \
                     its Session and branch parts with partRegistry",
                ));
            }
            let instance_names = match row.get("instanceNames") {
                None => Map::new(),
                Some(Value::Object(names)) => names.clone(),
                Some(_) => return Err(invalid("instanceNames must be an object")),
            };
            for (service, group) in &instance_names {
                let group = match group {
                    Value::String(group) if [SESSION_GROUP, BRANCH_GROUP].contains(&&**group) => {
                        group.as_str()
                    }
                    _ => {
                        return Err(invalid(
                            "an instanceNames entry must be \"session\" or \"branch\"",
                        ));
                    }
                };
                if !matches!(
                    dim_agent_runtime::names::registered_key(builder.catalog(), service),
                    Err(LoaderError::UnknownService(_))
                ) {
                    return Err(ServerError::Configuration(format!(
                        "instanceNames of row {id}: {service} is already a service"
                    )));
                }
                builder
                    .catalog_mut()
                    .register_shared_instance(service, group);
            }
            let provides = row
                .get("provides")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("TypeScript row requires RowSchema.provides"))?;
            if snapshots
                .get(name)
                .is_some_and(|snapshot| snapshot != provides)
            {
                return Err(invalid(
                    "rows of one module must share the same provides snapshot",
                ));
            }
            for service in provides.keys() {
                if let Some((family, owner)) = [
                    ("toolContribution:", "toolRegistry"),
                    ("sessionMethods:", "sessionMethods"),
                    ("managementMethods:", "managementMethods"),
                ]
                .into_iter()
                .find(|(family, _)| service.starts_with(family))
                {
                    return Err(invalid(&format!(
                        "TypeScript row provides the removed {family} name {service}; register through {owner} instead"
                    )));
                }
                if let Err(LoaderError::UnknownService(_)) =
                    dim_agent_runtime::names::registered_key(builder.catalog(), service)
                {
                    builder.catalog_mut().register_shared(service);
                }
            }
            snapshots.insert(name.to_owned(), provides.clone());
            let mut row = row.clone();
            if let Value::Object(fields) = &mut row {
                fields.remove("instanceNames");
            }
            rows.push(row);
        }
        let node = ForeignRuntime::node(&config.node, &config.js_runtime, config.anchor.clone());
        let python = config.python.as_ref().map(|python| {
            ForeignRuntime::python(
                &python.interpreter,
                python.packages.as_deref(),
                python.project.clone(),
            )
        });
        Ok(Self {
            node,
            python,
            snapshots,
            rows,
        })
    }
    pub fn runtimes(&self) -> impl Iterator<Item = &ForeignRuntime> {
        std::iter::once(&self.node).chain(&self.python)
    }
    pub fn resolver(&self, catalog: &ServiceCatalog) -> (SessionResolver, Arc<SnapshotResolver>) {
        let sessions = SessionResolver::npm(catalog, NODE_ROW);
        let snapshots = Arc::new(SnapshotResolver {
            sessions: sessions.clone(),
            snapshots: self.snapshots.clone(),
        });
        (sessions, snapshots)
    }
}

const NODE_ROW: &str = "session-node";
const PYTHON_ROW: &str = "py";
const ISOLATED_NODE_PREFIX: &str = "isolated-node:";
const ISOLATED_ROW_PREFIX: &str = "iso-node-";
const BINARY_PLUGIN_PREFIX: &str = "binary-plugin:";
const BINARY_ROW_PREFIX: &str = "bin-";
const HOST_RUTIS_RESOLVER_IMPORT: &str = r#"data:text/javascript,import{createRequire,registerHooks}from"node:module";import{join}from"node:path";import{pathToFileURL}from"node:url";const req=createRequire(pathToFileURL(join(process.cwd(),"package.json")));registerHooks({resolve(s,c,n){try{return n(s,c)}catch(e){if((e?.code==="ERR_MODULE_NOT_FOUND"||e?.code==="MODULE_NOT_FOUND")&&(s==="@arcships/rutis"||s.startsWith("@arcships/rutis/")))return{url:pathToFileURL(req.resolve(s)).href,shortCircuit:true};throw e}}});"#;

const GREETING_TIMEOUT: Duration = Duration::from_secs(30);
const ISOLATED_CRASH_WINDOW: Duration = Duration::from_secs(60);
const ISOLATED_MAX_CRASHES: usize = 3;
const ISOLATED_BACKOFFS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

fn prefixed_runtime_row(prefix: &str, name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_end_matches('-');
    if !slug.is_empty() && slug == name {
        return format!("{prefix}{slug}");
    }
    let digest = Sha256::digest(name.as_bytes());
    let suffix = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    if slug.is_empty() {
        format!("{prefix}{suffix}")
    } else {
        format!("{prefix}{slug}-{suffix}")
    }
}

pub(crate) fn isolated_node_row(name: &str) -> String {
    prefixed_runtime_row(ISOLATED_ROW_PREFIX, name)
}

pub(crate) fn isolated_node_module(row: &str) -> String {
    format!("{ISOLATED_NODE_PREFIX}{row}")
}

pub(crate) fn binary_plugin_row(name: &str) -> String {
    prefixed_runtime_row(BINARY_ROW_PREFIX, name)
}

pub(crate) fn binary_plugin_module(row: &str) -> String {
    format!("{BINARY_PLUGIN_PREFIX}{row}")
}

pub(crate) struct IsolatedNodeResolver;

impl Resolver for IsolatedNodeResolver {
    fn resolve<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Arc<Resolved>, LoaderError>> {
        Box::pin(async move {
            let Some(row) = name.strip_prefix(ISOLATED_NODE_PREFIX) else {
                return Err(LoaderError::NotFound {
                    name: name.to_owned(),
                });
            };
            if !row.starts_with(ISOLATED_ROW_PREFIX) || PeerId::new(row).is_err() {
                return Err(LoaderError::Resolve {
                    name: name.to_owned(),
                    message: format!("invalid isolated node runtime row {row:?}"),
                });
            }
            Ok(Arc::new(Resolved::new(Arc::new(IsolatedNodeFactory {
                row: row.to_owned(),
            }))))
        })
    }
}

struct IsolatedNodeFactory {
    row: String,
}

impl PluginFactory<Value> for IsolatedNodeFactory {
    fn name(&self) -> &str {
        &self.row
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![Key::<LaunchCommand>::dynamic("nodeRuntime").erase()]
    }

    fn validate_config(&self, _config: &Value) -> std::result::Result<(), Error> {
        Ok(())
    }

    fn build(&self, _config: &Value) -> std::result::Result<Box<dyn DynPlugin>, Error> {
        Ok(Box::new(IsolatedRuntimeConnection::from_service(
            self.row.clone(),
            Key::dynamic("nodeRuntime"),
        )))
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BinaryRuntimeConfig {
    entry: PathBuf,
    dir: PathBuf,
}

impl BinaryRuntimeConfig {
    fn parse(config: &Value) -> std::result::Result<Self, Error> {
        let parsed: Self = serde_json::from_value(config.clone()).map_err(|error| {
            Error::msg(format!("invalid binary plugin runtime config: {error}"))
        })?;
        if !parsed.entry.is_absolute() || !parsed.dir.is_absolute() {
            return Err(Error::msg(
                "binary plugin runtime entry and dir must be absolute paths",
            ));
        }
        Ok(parsed)
    }
}

pub(crate) struct BinaryPluginResolver;

impl Resolver for BinaryPluginResolver {
    fn resolve<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Arc<Resolved>, LoaderError>> {
        Box::pin(async move {
            let Some(row) = name.strip_prefix(BINARY_PLUGIN_PREFIX) else {
                return Err(LoaderError::NotFound {
                    name: name.to_owned(),
                });
            };
            if !row.starts_with(BINARY_ROW_PREFIX) || PeerId::new(row).is_err() {
                return Err(LoaderError::Resolve {
                    name: name.to_owned(),
                    message: format!("invalid binary plugin runtime row {row:?}"),
                });
            }
            Ok(Arc::new(Resolved::new(Arc::new(BinaryPluginFactory {
                row: row.to_owned(),
            }))))
        })
    }
}

#[derive(Clone)]
pub(crate) struct BinarySessionResolver {
    sessions: SessionResolver,
}

impl BinarySessionResolver {
    pub(crate) fn new(catalog: &ServiceCatalog) -> Self {
        Self {
            sessions: SessionResolver::new(catalog),
        }
    }

    pub(crate) fn attach(&self, loader: &rutis_loader::Loader) {
        self.sessions.attach(loader);
    }
}

impl Resolver for BinarySessionResolver {
    fn resolve<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Arc<Resolved>, LoaderError>> {
        Box::pin(async move {
            let matches_binary_row = name.split_once(':').is_some_and(|(row, plugin)| {
                row.starts_with(BINARY_ROW_PREFIX) && !plugin.is_empty()
            });
            if !matches_binary_row {
                return Err(LoaderError::NotFound {
                    name: name.to_owned(),
                });
            }
            self.sessions.resolve(name).await
        })
    }
}

struct BinaryPluginFactory {
    row: String,
}

impl PluginFactory<Value> for BinaryPluginFactory {
    fn name(&self) -> &str {
        &self.row
    }

    fn injects(&self) -> Vec<TypeKey> {
        Vec::new()
    }

    fn validate_config(&self, config: &Value) -> std::result::Result<(), Error> {
        BinaryRuntimeConfig::parse(config).map(|_| ())
    }

    fn build(&self, config: &Value) -> std::result::Result<Box<dyn DynPlugin>, Error> {
        let cfg = BinaryRuntimeConfig::parse(config)?;
        let launcher = Launcher::new(&cfg.entry)
            .cwd(&cfg.dir)
            .inherit_fd()
            .stdin(Stdio::Null)
            .stdout(Stdio::Null)
            .stderr(log_lines_owned(self.row.clone()));
        let command = Arc::new(LaunchCommand {
            launcher,
            anchor: cfg.dir,
            status: Arc::new(RuntimeStatus::new()),
        });
        Ok(Box::new(IsolatedRuntimeConnection::direct(
            self.row.clone(),
            command,
        )))
    }
}

enum IsolatedLaunch {
    Service(Key<LaunchCommand>),
    Direct(Arc<LaunchCommand>),
}

struct IsolatedRuntimeConnection {
    row: String,
    source: IsolatedLaunch,
}

impl IsolatedRuntimeConnection {
    fn from_service(row: String, command: Key<LaunchCommand>) -> Self {
        Self {
            row,
            source: IsolatedLaunch::Service(command),
        }
    }

    fn direct(row: String, command: Arc<LaunchCommand>) -> Self {
        Self {
            row,
            source: IsolatedLaunch::Direct(command),
        }
    }
}

struct MountedSession {
    view: rutis::host::FiberView,
    states: watch::Receiver<rutis::host::Snapshot>,
}

async fn spawn_isolated_session(
    ctx: &Ctx,
    row: &str,
    command: &LaunchCommand,
    active_processes: &Arc<Mutex<Option<Processes>>>,
) -> std::result::Result<MountedSession, String> {
    let processes = Processes::default();
    *active_processes.lock().unwrap() = Some(processes.clone());
    let id = PeerId::new(row).map_err(|error| error.to_string())?;
    let started = tokio::select! {
        started = command.launcher.start(&id, &command.anchor, &processes) => started,
        () = ctx.cancelled() => return Err("unloading".into()),
    };
    let channel = match started {
        Ok(channel) => channel,
        Err(error) => {
            processes.kill();
            processes.ended().await;
            return Err(error.to_string());
        }
    };
    let greeted = tokio::select! {
        greeted = rutis_bridge::pipe::greeted(channel, GREETING_TIMEOUT) => greeted,
        () = ctx.cancelled() => {
            processes.kill();
            processes.ended().await;
            return Err("unloading".into());
        }
    };
    let channel = match greeted {
        Ok(channel) => channel,
        Err(why) => {
            processes.kill();
            processes.ended().await;
            return Err(why);
        }
    };
    let view = ctx.plugin(Session::new(channel));
    let mut states = view.watch();
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(MountedSession { view, states }),
            FiberState::Failed | FiberState::Disposed => {
                let why = snapshot.error.map_or_else(
                    || "the isolated runtime ended as it started".into(),
                    |error| error.to_string(),
                );
                let _ = view.dispose().await;
                processes.kill();
                processes.ended().await;
                return Err(why);
            }
            _ => {}
        }
        tokio::select! {
            changed = states.changed() => if changed.is_err() {
                let _ = view.dispose().await;
                processes.kill();
                processes.ended().await;
                return Err("the isolated runtime ended as it started".into());
            },
            () = ctx.cancelled() => {
                let _ = view.dispose().await;
                processes.kill();
                processes.ended().await;
                return Err("unloading".into());
            }
        }
    }
}

fn record_crash(crashes: &mut VecDeque<Instant>, now: Instant) -> Option<Duration> {
    while crashes
        .front()
        .is_some_and(|at| now.saturating_duration_since(*at) >= ISOLATED_CRASH_WINDOW)
    {
        crashes.pop_front();
    }
    crashes.push_back(now);
    if crashes.len() >= ISOLATED_MAX_CRASHES {
        None
    } else {
        let index = (crashes.len() - 1).min(ISOLATED_BACKOFFS.len() - 1);
        Some(ISOLATED_BACKOFFS[index])
    }
}

impl DynPlugin for IsolatedRuntimeConnection {
    fn name(&self) -> &str {
        &self.row
    }
    fn injects(&self) -> Vec<TypeKey> {
        match &self.source {
            IsolatedLaunch::Service(command) => vec![command.erase()],
            IsolatedLaunch::Direct(_) => Vec::new(),
        }
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, std::result::Result<Effect, Error>> {
        Box::pin(async move {
            let command = match &self.source {
                IsolatedLaunch::Service(command) => ctx.require_at(command)?,
                IsolatedLaunch::Direct(command) => command.clone(),
            };
            let status = Arc::new(RuntimeStatus::new());
            status.set(RuntimeState::Starting);
            ctx.provide_at(RuntimeStatus::key(&self.row), status.clone())?;
            let active_processes: Arc<Mutex<Option<Processes>>> = Arc::default();
            let watching: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
            {
                let (active_processes, watching) = (active_processes.clone(), watching.clone());
                ctx.effect(move || async move {
                    if let Some(watcher) = watching.lock().unwrap().take() {
                        watcher.abort();
                    }
                    let processes = active_processes.lock().unwrap().take();
                    if let Some(processes) = processes {
                        processes.kill();
                        processes.ended().await;
                    }
                    Ok(())
                })?;
            }
            let first = spawn_isolated_session(ctx, &self.row, &command, &active_processes).await;
            if ctx.cancellation_token().is_cancelled() {
                return Ok(Effect::Done);
            }
            let mut crashes = VecDeque::new();
            let initial = match first {
                Ok(mounted) => {
                    status.set(RuntimeState::Ready);
                    Some(mounted)
                }
                Err(why) => {
                    match record_crash(&mut crashes, Instant::now()) {
                        Some(delay) => {
                            status.set(RuntimeState::Down(format!(
                                "isolated runtime failed to start (retrying in {}s): {why}",
                                delay.as_secs()
                            )));
                        }
                        None => {
                            status.set(RuntimeState::Down(why));
                            return Ok(Effect::Done);
                        }
                    }
                    None
                }
            };
            let supervisor_ctx = ctx.clone();
            let row = self.row.clone();
            let supervisor_status = status.clone();
            let supervisor_processes = active_processes.clone();
            let unloading = ctx.cancellation_token();
            let task = tokio::spawn(async move {
                let mut current = initial;
                loop {
                    if let Some(mut mounted) = current.take() {
                        tokio::select! {
                            _ = mounted.states.wait_for(|snapshot| {
                                matches!(snapshot.state, FiberState::Failed | FiberState::Disposed)
                            }) => {}
                            () = unloading.cancelled() => return,
                        }
                        if unloading.is_cancelled() {
                            return;
                        }
                        let _ = mounted.view.dispose().await;
                        let processes = supervisor_processes.lock().unwrap().take();
                        let exit_reason = if let Some(processes) = processes {
                            processes.kill();
                            processes.ended().await;
                            processes
                                .status()
                                .unwrap_or_else(|| "the isolated runtime exited".into())
                        } else {
                            "the isolated runtime exited".into()
                        };
                        match record_crash(&mut crashes, Instant::now()) {
                            Some(delay) => {
                                tracing::warn!(
                                    runtime = %row,
                                    delay_secs = delay.as_secs(),
                                    reason = %exit_reason,
                                    "isolated plugin runtime exited; restarting"
                                );
                                supervisor_status.set(RuntimeState::Down(format!(
                                    "restarting in {}s after exit: {exit_reason}",
                                    delay.as_secs()
                                )));
                                tokio::select! {
                                    () = tokio::time::sleep(delay) => {}
                                    () = unloading.cancelled() => return,
                                }
                            }
                            None => {
                                tracing::error!(
                                    runtime = %row,
                                    reason = %exit_reason,
                                    "isolated plugin runtime circuit breaker open"
                                );
                                supervisor_status.set(RuntimeState::Down(format!(
                                    "circuit breaker open after {ISOLATED_MAX_CRASHES} crashes in {}s: {exit_reason}",
                                    ISOLATED_CRASH_WINDOW.as_secs()
                                )));
                                return;
                            }
                        }
                    } else {
                        let delay = ISOLATED_BACKOFFS[0];
                        tokio::select! {
                            () = tokio::time::sleep(delay) => {}
                            () = unloading.cancelled() => return,
                        }
                    }
                    if unloading.is_cancelled() {
                        return;
                    }
                    supervisor_status.set(RuntimeState::Starting);
                    match spawn_isolated_session(
                        &supervisor_ctx,
                        &row,
                        &command,
                        &supervisor_processes,
                    )
                    .await
                    {
                        Ok(mounted) => {
                            supervisor_status.set(RuntimeState::Ready);
                            current = Some(mounted);
                        }
                        Err(why) => {
                            if unloading.is_cancelled() {
                                return;
                            }
                            match record_crash(&mut crashes, Instant::now()) {
                                Some(delay) => {
                                    supervisor_status.set(RuntimeState::Down(format!(
                                        "restarting in {}s after start failure: {why}",
                                        delay.as_secs()
                                    )));
                                    tokio::select! {
                                        () = tokio::time::sleep(delay) => {}
                                        () = unloading.cancelled() => return,
                                    }
                                }
                                None => {
                                    supervisor_status.set(RuntimeState::Down(format!(
                                        "circuit breaker open after {ISOLATED_MAX_CRASHES} crashes in {}s: {why}",
                                        ISOLATED_CRASH_WINDOW.as_secs()
                                    )));
                                    return;
                                }
                            }
                        }
                    }
                }
            });
            *watching.lock().unwrap() = Some(task);
            Ok(Effect::Done)
        })
    }
}

impl ForeignRuntime {
    fn new(row: &'static str, command: &'static str, launcher: Launcher, anchor: PathBuf) -> Self {
        let launcher = launcher
            .inherit_fd()
            .stdin(Stdio::Null)
            .stdout(Stdio::Null)
            .stderr(log_lines(row));
        Self {
            row,
            command: Key::dynamic(command),
            launch: Arc::new(LaunchCommand {
                launcher,
                anchor,
                status: Arc::new(RuntimeStatus::new()),
            }),
        }
    }
    pub fn connection(&self) -> RuntimeConnection {
        RuntimeConnection {
            row: self.row,
            command: self.command.clone(),
        }
    }

    pub(crate) fn node(interpreter: &Path, js_runtime: &Path, anchor: PathBuf) -> Self {
        Self::new(
            NODE_ROW,
            "nodeRuntime",
            Launcher::new(interpreter)
                .arg("--import")
                .arg(HOST_RUTIS_RESOLVER_IMPORT)
                .arg("--import")
                .arg("tsx")
                .arg(js_runtime.join("src/runner.mjs"))
                .cwd(js_runtime),
            anchor,
        )
    }

    pub(crate) fn python(interpreter: &Path, packages: Option<&Path>, project: PathBuf) -> Self {
        let inherited = std::env::var_os("PYTHONPATH").filter(|path| !path.is_empty());
        let entries: Vec<PathBuf> = packages
            .iter()
            .map(|path| path.to_path_buf())
            .chain([project.clone()])
            .chain(inherited.iter().flat_map(std::env::split_paths))
            .collect();
        let path =
            std::env::join_paths(&entries).unwrap_or_else(|_| project.clone().into_os_string());
        Self::new(
            PYTHON_ROW,
            "pythonRuntime",
            Launcher::new(interpreter)
                .arg("-m")
                .arg("rutis")
                .env("PYTHONPATH", path)
                .env("PYTHONUNBUFFERED", "1")
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .cwd(&project),
            project,
        )
    }
}

fn log_lines(runtime: &'static str) -> Stdio {
    log_lines_owned(runtime.to_owned())
}

fn log_lines_owned(runtime: String) -> Stdio {
    Stdio::Pipe(Arc::new(move || {
        let (reader, writer) = std::io::pipe()?;
        let runtime = runtime.clone();
        std::thread::Builder::new()
            .name(format!("{runtime} stderr"))
            .spawn(move || {
                let mut reader = std::io::BufReader::new(reader);
                let mut line = Vec::new();
                while matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
                    let text = String::from_utf8_lossy(&line);
                    tracing::warn!(%runtime, "{}", text.trim_end());
                    line.clear();
                }
            })?;
        Ok(writer.into())
    }))
}

pub struct RuntimeStatus {
    state: Mutex<RuntimeState>,
    changed: watch::Sender<RuntimeState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    Starting,
    Ready,
    Down(String),
}

impl RuntimeStatus {
    fn new() -> Self {
        let (changed, _) = watch::channel(RuntimeState::Starting);
        Self {
            state: Mutex::new(RuntimeState::Starting),
            changed,
        }
    }
    pub fn key(row: &str) -> Key<RuntimeStatus> {
        Key::dynamic(row.to_owned())
    }
    pub fn state(&self) -> RuntimeState {
        self.state.lock().unwrap().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<RuntimeState> {
        self.changed.subscribe()
    }
    fn set(&self, state: RuntimeState) {
        *self.state.lock().unwrap() = state.clone();
        self.changed.send_replace(state);
    }
}

pub(crate) struct RuntimeConnection {
    row: &'static str,
    command: Key<LaunchCommand>,
}

impl DynPlugin for RuntimeConnection {
    fn name(&self) -> &str {
        self.row
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.command.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, std::result::Result<Effect, Error>> {
        Box::pin(async move {
            let command = ctx.require_at(&self.command)?;
            let status = command.status();
            status.set(RuntimeState::Starting);
            ctx.provide_at(RuntimeStatus::key(self.row), status.clone())?;
            let processes = Processes::default();
            let watching: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
            {
                let (processes, watching) = (processes.clone(), watching.clone());
                ctx.effect(move || async move {
                    if let Some(watcher) = watching.lock().unwrap().take() {
                        watcher.abort();
                    }
                    processes.kill();
                    processes.ended().await;
                    Ok(())
                })?;
            }
            let down = |why: String| {
                status.set(RuntimeState::Down(why));
                Ok(Effect::Done)
            };
            let id = PeerId::new(self.row).expect("a runtime row is a peer id");
            let started = tokio::select! {
                started = command.launcher.start(&id, &command.anchor, &processes) => started,
                () = ctx.cancelled() => return Ok(Effect::Done),
            };
            let channel = match started {
                Ok(channel) => channel,
                Err(error) => return down(error.to_string()),
            };
            let greeted = tokio::select! {
                greeted = rutis_bridge::pipe::greeted(channel, GREETING_TIMEOUT) => greeted,
                () = ctx.cancelled() => return Ok(Effect::Done),
            };
            let channel = match greeted {
                Ok(channel) => channel,
                Err(why) => return down(why),
            };
            let session = ctx.plugin(Session::new(channel));
            let mut states = session.watch();
            loop {
                let snapshot = states.borrow_and_update().clone();
                match snapshot.state {
                    FiberState::Active => break,
                    FiberState::Failed | FiberState::Disposed => {
                        return down(snapshot.error.map_or_else(
                            || "the runtime ended as it started".into(),
                            |error| error.to_string(),
                        ));
                    }
                    _ => {}
                }
                tokio::select! {
                    changed = states.changed() => if changed.is_err() {
                        return down("the runtime ended as it started".into());
                    },
                    () = ctx.cancelled() => return Ok(Effect::Done),
                }
            }
            status.set(RuntimeState::Ready);
            let unloading = ctx.cancellation_token();
            let watcher = tokio::spawn(async move {
                let _ = states
                    .wait_for(|snapshot| {
                        matches!(snapshot.state, FiberState::Failed | FiberState::Disposed)
                    })
                    .await;
                if unloading.is_cancelled() {
                    return;
                }
                processes.ended().await;
                status.set(RuntimeState::Down(
                    processes
                        .status()
                        .unwrap_or_else(|| "the runtime's session ended".into()),
                ));
            });
            *watching.lock().unwrap() = Some(watcher);
            Ok(Effect::Done)
        })
    }
}

pub(crate) struct SnapshotResolver {
    sessions: SessionResolver,
    snapshots: HashMap<String, Map<String, Value>>,
}
impl Resolver for SnapshotResolver {
    fn resolve<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Arc<Resolved>, LoaderError>> {
        Box::pin(async move {
            let snapshot = self.snapshots.get(name);
            let original = self.sessions.resolve(name).await?;
            match (snapshot, original.meta.get("provides")) {
                (None, _) => {}
                (Some(snapshot), Some(Value::Object(actual))) if actual == snapshot => {}
                (Some(_), None)
                    if original.schema.is_none()
                        && original.meta.get("schema").is_some_and(Value::is_string) => {}
                _ => {
                    return Err(LoaderError::Resolve {
                        name: name.into(),
                        message: "row provides differs from its structural declaration".into(),
                    });
                }
            }
            let mut resolved = Resolved::new(original.factory.clone())
                .with_schema(original.schema.clone())
                .with_meta(original.meta.clone());
            if original.foreign_scope {
                resolved = resolved.with_foreign_scope();
            }
            if let Some(scoped) = original.scoped.clone() {
                resolved = resolved.with_scoped(scoped);
            }
            if let Some(declares) = &original.declares {
                resolved = resolved.with_declarations(declares.clone());
            }
            Ok(Arc::new(resolved))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Parts, SessionTypeScriptConfig};
    use dim_agent_runtime::{AgentBuilder, AgentConfig, names::name_of};
    use rutis_loader::resolve::Build;
    use rutis_loader::{LoaderError, ServiceCatalog};

    #[test]
    fn crossing_services_are_named_and_grouped_as_the_rust_binding_names_them() {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        dim_agent_capabilities::register_names(&mut builder);
        crate::register_names(builder.catalog_mut());
        let rust = builder.catalog().clone();
        super::share_names(builder.catalog_mut());
        for (name, group) in super::crossing_instance_names() {
            let grouped = |catalog: &ServiceCatalog| match catalog.key_in(&name, &Build::default())
            {
                Err(LoaderError::OutsideInstance { group, .. }) => Some(group),
                _ => None,
            };
            assert_eq!(grouped(&rust).as_deref(), Some(group), "{name}");
            assert_eq!(grouped(builder.catalog()).as_deref(), Some(group), "{name}");
            assert!(builder.catalog().is_shared(&name), "{name}");
        }
        for name in [
            name_of::<crate::agents::Sessions>(),
            name_of::<crate::agents::SessionPermissions>(),
        ] {
            assert!(builder.catalog().is_shared(&name), "{name}");
            assert!(builder.catalog().key(&name).is_some(), "{name}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_launch_command_that_cannot_start_is_down_with_its_error() {
        use super::{ForeignRuntime, RuntimeState, RuntimeStatus};
        use rutis::host::CtxHost;
        let runtime = ForeignRuntime::new(
            "session-node",
            "nodeRuntime",
            rutis_bridge::runtime::Launcher::new("/nonexistent/node"),
            "/nonexistent/package.json".into(),
        );
        let root = rutis::Ctx::root_with(tokio::runtime::Handle::current());
        root.provide_at(runtime.command.clone(), runtime.launch.clone())
            .unwrap();
        let row = root.plugin(runtime.connection());
        (&row).await.unwrap();
        let status = root.get_at(&RuntimeStatus::key("session-node")).unwrap();
        assert!(
            matches!(status.state(), RuntimeState::Down(why) if why.contains("/nonexistent/node")),
            "{:?}",
            status.state()
        );
        assert_eq!(row.state().state, rutis::host::FiberState::Active);
        root.shutdown().await.unwrap();
    }

    #[test]
    fn a_row_providing_a_removed_contribution_family_is_refused() {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        let config = SessionTypeScriptConfig {
            node: "/nonexistent/node".into(),
            js_runtime: "/nonexistent/runtime.js".into(),
            anchor: "/nonexistent/package.json".into(),
            python: None,
            acquire: None,
            rows: vec![serde_json::json!({
                "id": "legacy",
                "name": "/nonexistent/legacy.js",
                "provides": {"toolContribution:ask_user": {}},
            })],
        };
        let error = match Parts::new(&config, &mut builder) {
            Ok(_) => panic!("a removed contribution family must be refused"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("removed toolContribution:"),
            "{error}"
        );
    }
}
