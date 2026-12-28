#![allow(
    dead_code,
    reason = "shared integration test fixture keeps unused helper hooks"
)]

pub use dim_agent_capabilities::timeline_tree::{SessionTreeExt, TimelineTree, TreeTestExt};
use dim_agent_capabilities::{
    agent_loop::environment_clients::{Connection, SessionPresences},
    defaults,
    history::HistoryRenderer,
    host::*,
    host_platform::execution_settings::ExecutionSettings,
    host_platform::{
        ExecShellRuntime, HostFacts, HostPlatform, Os, OutputEncoding, ShellEdition, ShellSource,
        ShellStatus,
    },
    model_provider::ModelProviderPlugin,
    permission::PermissionRules,
    prompt::settings::PromptSettings,
    prompt::sources as prompt_sources,
    skills::settings::SkillSettings,
    skills::{self, MemorySkillSettings, SkillsCatalogPlugin, SkillsManagement},
};
use dim_agent_runtime::testing::MinimalHost;
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::*;
use dim_agent_types::*;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};

pub const FLOW_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

pub const APP_SERVER_DEFAULT_FILTER: &str =
    "error,dim_app_server=warn,dim_agent_aimux=warn,dim_codemode=warn";

#[derive(Clone, Default)]
pub struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Logs {
    pub fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        eprint!("{}", String::from_utf8_lossy(bytes));
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub fn logs() -> Logs {
    static LOGS: std::sync::OnceLock<Logs> = std::sync::OnceLock::new();
    LOGS.get_or_init(Logs::default).clone()
}

pub async fn settled<T>(what: &str, fact: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(FLOW_GUARD, fact)
        .await
        .unwrap_or_else(|_| panic!("the flow never observed that {what}"))
}
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub struct Dirs {
    pub root: PathBuf,
    pub home: PathBuf,
}
impl Dirs {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "dim-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self { root, home }
    }
    pub fn dir(&self, rel: &str) -> PathBuf {
        let path = self.root.join(rel);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
    pub fn write(&self, path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}
impl Drop for Dirs {
    fn drop(&mut self) {
        #[cfg(unix)]
        restore_permissions(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
#[cfg(unix)]
fn restore_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                restore_permissions(&path);
            } else {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
            }
        }
    }
}

pub fn skill_file(name: &str, description: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n")
}

pub fn platform(home: &Path) -> HostFacts {
    let mut facts = HostFacts::from_process(ShellStatus::Available(ExecShellRuntime {
        executable_path: "/bin/zsh".into(),
        edition: ShellEdition::Zsh,
        source: ShellSource::Login,
        output_encoding: OutputEncoding::Utf8,
    }))
    .unwrap();
    facts.home = home.to_owned();
    facts.os = Os::Linux;
    facts.arch = "x64".into();
    facts.timezone = Some("Asia/Shanghai".into());
    facts.env.clear();
    facts.execution = Some(Arc::new(
        dim_agent_capabilities::host_platform::execution_settings::ExecutionSettings::fixed(
            dim_agent_capabilities::host_platform::execution_settings::Switches::default(),
        ),
    ));
    facts
}

pub enum Step {
    Tool(&'static str, serde_json::Value),
    Text(&'static str),
}

#[derive(Default)]
pub struct ScriptedModel(Mutex<VecDeque<Step>>);
impl ScriptedModel {
    pub fn push(&self, step: Step) {
        self.0.lock().unwrap().push_back(step);
    }
}
impl ModelDriver for ScriptedModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let step = self.0.lock().unwrap().pop_front();
        Box::pin(async move {
            let id = "message".to_owned();
            let (body, reason) = match step {
                Some(Step::Tool(name, input)) => {
                    let call = ToolCall {
                        id: format!("call-{}", uuid_like()),
                        name: name.into(),
                        input: input.as_object().unwrap().clone(),
                    };
                    let start = ModelChunk::ToolStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    };
                    (
                        vec![start, ModelChunk::ToolUse(call)],
                        ModelStopReason::ToolUse,
                    )
                }
                Some(Step::Text(text)) => (
                    vec![ModelChunk::Text(text.into()), ModelChunk::TextEnd],
                    ModelStopReason::EndTurn,
                ),
                None => (
                    vec![ModelChunk::Text("ok".into()), ModelChunk::TextEnd],
                    ModelStopReason::EndTurn,
                ),
            };
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            chunks.extend(body.into_iter().map(Ok));
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: id,
                reason,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}
fn uuid_like() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}
#[derive(Default)]
pub struct Gate {
    pub entered: Notify,
    pub release: Notify,
}
pub struct GateTools(pub Arc<Gate>);
impl ToolDriver for GateTools {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut gate = dim_agent_capabilities::tool_registry::definition(
            "gate",
            "Wait until the test releases it.",
            serde_json::json!({"type":"object"}),
        );
        gate.risk = Some("session".into());
        vec![gate]
    }
    fn execute(
        &self,
        _: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            self.0.entered.notify_one();
            self.0.release.notified().await;
            Ok(ToolResult::text("gated"))
        })
    }
}

#[derive(Default)]
pub struct AssemblyHold {
    armed: std::sync::atomic::AtomicBool,
    pub entered: Notify,
    pub release: Notify,
}
impl AssemblyHold {
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
}
struct AssemblyHoldPlugin(Arc<AssemblyHold>);
impl rutis::Plugin for AssemblyHoldPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "AssemblyHold"
    }
    async fn apply(&self, _: &rutis::Ctx, (): ()) -> rutis::Result {
        if self.0.armed.swap(false, Ordering::SeqCst) {
            self.0.entered.notify_one();
            self.0.release.notified().await;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct BranchHold {
    armed: std::sync::atomic::AtomicBool,
    pub entered: Notify,
    pub release: Notify,
}
impl BranchHold {
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
}
struct BranchHoldPlugin(Arc<BranchHold>);
impl rutis::Plugin for BranchHoldPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "BranchHold"
    }
    async fn apply(&self, _: &rutis::Ctx, (): ()) -> rutis::Result {
        if self.0.armed.swap(false, Ordering::SeqCst) {
            self.0.entered.notify_one();
            self.0.release.notified().await;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct OpeningDispatchHold {
    armed: std::sync::atomic::AtomicBool,
    pub entered: Notify,
    pub release: Notify,
}
impl OpeningDispatchHold {
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
}
struct OpeningDispatchHoldPlugin {
    hold: Arc<OpeningDispatchHold>,
    dispatcher: Key<Dispatcher>,
}
impl OpeningDispatchHoldPlugin {
    fn new(names: &Names<'_>, hold: Arc<OpeningDispatchHold>) -> rutis::Result<Self> {
        Ok(Self {
            hold,
            dispatcher: names.key()?,
        })
    }
}
impl DynPlugin for OpeningDispatchHoldPlugin {
    fn name(&self) -> &str {
        "OpeningDispatchHold"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.dispatcher.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let hold = self.hold.clone();
            dispatcher.listen(
                ctx,
                "OpeningDispatchHold".to_owned(),
                vec!["branch/start".to_owned()],
                Arc::new(move |_| {
                    let hold = hold.clone();
                    Box::pin(async move {
                        if hold.armed.swap(false, Ordering::SeqCst) {
                            hold.entered.notify_one();
                            hold.release.notified().await;
                        }
                        Ok(())
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Default)]
pub struct LifecycleProbe {
    pub events: Mutex<Vec<(String, &'static str)>>,
    pub recorded: Notify,
    lifecycles: Mutex<std::collections::HashMap<String, Arc<SessionLifecycle>>>,
    scopes: Mutex<std::collections::HashMap<String, Arc<SessionScope>>>,
    rows: Mutex<std::collections::HashMap<String, rutis::Ctx>>,
    trees: Mutex<std::collections::HashMap<String, Arc<TimelineTree>>>,
    hold_close: std::sync::atomic::AtomicBool,
    pub close_held: Notify,
    pub release_close: Notify,
}
pub struct KeptHold {
    release: tokio_util::sync::DropGuard,
    task: tokio::task::JoinHandle<dim_agent_runtime::Result<serde_json::Value>>,
}
impl KeptHold {
    pub async fn release(self) {
        drop(self.release);
        let _ = self.task.await;
    }
}

impl LifecycleProbe {
    pub fn hold_next_close(&self) {
        self.hold_close.store(true, Ordering::SeqCst);
    }
    pub fn lifecycle(&self, session: &str) -> Arc<SessionLifecycle> {
        self.lifecycles.lock().unwrap()[session].clone()
    }
    pub async fn keep_open(&self, session: &str) -> Option<KeptHold> {
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();
        let stop = tokio_util::sync::CancellationToken::new();
        let wait = stop.clone();
        let release = stop.drop_guard();
        let scope = self.scope(session);
        let row = self.row(session);
        let task = tokio::spawn(async move {
            scope
                .keep(&row, move || {
                    Box::pin(async move {
                        let _ = acquired_tx.send(());
                        wait.cancelled().await;
                        Ok(serde_json::Value::Null)
                    })
                })
                .await
        });
        if acquired_rx.await.is_err() {
            drop(release);
            let _ = task.await;
            return None;
        }
        Some(KeptHold { release, task })
    }
    pub fn scope(&self, session: &str) -> Arc<SessionScope> {
        self.scopes.lock().unwrap()[session].clone()
    }
    pub fn row(&self, session: &str) -> rutis::Ctx {
        self.rows.lock().unwrap()[session].clone()
    }
    pub fn tree(&self, session: &str) -> Arc<TimelineTree> {
        self.trees.lock().unwrap()[session].clone()
    }
    pub fn count(&self, event: &str) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, recorded)| *recorded == event)
            .count()
    }
    pub async fn wait_for(&self, event: &str, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let recorded = self.recorded.notified();
                if self.count(event) >= count {
                    return;
                }
                recorded.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{count} {event} events: {:?}", self.events.lock().unwrap()));
    }
    fn record(&self, session: &str, event: &'static str) {
        self.events.lock().unwrap().push((session.into(), event));
        self.recorded.notify_waiters();
    }
}
struct LifecycleProbePlugin {
    probe: Arc<LifecycleProbe>,
    lifecycle: Key<SessionLifecycle>,
    identity: Key<SessionScope>,
    tree: Key<TimelineTree>,
}
impl LifecycleProbePlugin {
    fn new(names: &Names<'_>, probe: Arc<LifecycleProbe>) -> rutis::Result<Self> {
        Ok(Self {
            probe,
            lifecycle: names.key()?,
            identity: names.key()?,
            tree: names.key()?,
        })
    }
}
impl DynPlugin for LifecycleProbePlugin {
    fn name(&self) -> &str {
        "LifecycleProbe"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.lifecycle.erase(),
            self.identity.erase(),
            self.tree.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let identity = ctx.require_at(&self.identity)?;
            let tree = ctx.require_at(&self.tree)?;
            let probe = self.probe.clone();
            let id = identity.session_id();
            probe
                .lifecycles
                .lock()
                .unwrap()
                .insert(id.clone(), lifecycle.clone());
            probe
                .scopes
                .lock()
                .unwrap()
                .insert(id.clone(), identity.clone());
            probe.rows.lock().unwrap().insert(id.clone(), ctx.clone());
            probe.trees.lock().unwrap().insert(id.clone(), tree);
            probe.record(&id, "applied");
            let task = tokio::spawn(async move {
                let published = lifecycle.activated().await;
                probe.record(&id, if published { "active" } else { "inactive" });
                if published {
                    lifecycle.closing().await;
                    probe.record(&id, "closing");
                }
            });
            let probe = self.probe.clone();
            ctx.effect(move || async move {
                if probe.hold_close.swap(false, Ordering::SeqCst) {
                    probe.close_held.notify_one();
                    probe.release_close.notified().await;
                }
                let _ = task.await;
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

pub struct StartupFault {
    faults: Vec<FaultKind>,
    after_publication: bool,
    session: Mutex<Option<String>>,
    lifecycle: Mutex<Option<Arc<SessionLifecycle>>>,
    pub reported: Arc<Notify>,
}
impl StartupFault {
    pub fn while_assembling() -> Self {
        Self::recorded(vec![FaultKind::Component])
    }
    pub fn storage_after_component() -> Self {
        Self::recorded(vec![FaultKind::Component, FaultKind::Storage])
    }
    pub fn reported_by_hand() -> Self {
        Self::recorded(vec![])
    }
    pub fn after_publication() -> Self {
        Self {
            after_publication: true,
            ..Self::while_assembling()
        }
    }
    fn recorded(faults: Vec<FaultKind>) -> Self {
        Self {
            faults,
            after_publication: false,
            session: Mutex::default(),
            lifecycle: Mutex::default(),
            reported: Arc::default(),
        }
    }
    pub fn session(&self) -> String {
        self.session
            .lock()
            .unwrap()
            .clone()
            .expect("the fault part applied")
    }
    pub fn lifecycle(&self) -> Arc<SessionLifecycle> {
        self.lifecycle
            .lock()
            .unwrap()
            .clone()
            .expect("the fault part applied")
    }
}
#[derive(Clone, Copy)]
enum FaultKind {
    Component,
    Storage,
}
impl FaultKind {
    fn fault(self) -> SessionFault {
        match self {
            Self::Component => SessionFault::Fault {
                component: "StartupFault".into(),
                message: "the part reported a fault".into(),
            },
            Self::Storage => SessionFault::Storage("the probe store failed".into()),
        }
    }
}
struct StartupFaultPlugin {
    fault: Arc<StartupFault>,
    lifecycle: Key<SessionLifecycle>,
    identity: Key<SessionScope>,
}
impl StartupFaultPlugin {
    fn new(names: &Names<'_>, fault: Arc<StartupFault>) -> rutis::Result<Self> {
        Ok(Self {
            fault,
            lifecycle: names.key()?,
            identity: names.key()?,
        })
    }
}
impl DynPlugin for StartupFaultPlugin {
    fn name(&self) -> &str {
        "StartupFault"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.lifecycle.erase(), self.identity.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let id = ctx.require_at(&self.identity)?.session_id();
            *self.fault.session.lock().unwrap() = Some(id);
            *self.fault.lifecycle.lock().unwrap() = Some(lifecycle.clone());
            if self.fault.after_publication {
                let reported = self.fault.reported.clone();
                let faults = self.fault.faults.clone();
                tokio::spawn(async move {
                    if lifecycle.activated().await {
                        for fault in faults {
                            lifecycle.report_fault(fault.fault());
                        }
                        reported.notify_one();
                    }
                });
            } else {
                for fault in &self.fault.faults {
                    lifecycle.report_fault(fault.fault());
                }
                self.fault.reported.notify_one();
            }
            Ok(Effect::Done)
        })
    }
}

pub struct Env {
    pub root: rutis::Ctx,
    pub agent: MinimalHost,
    pub model: Arc<ScriptedModel>,
    pub gate: Arc<Gate>,
    pub today: Arc<Mutex<String>>,
    pub settings: Arc<dyn SkillSettings>,
}
impl Env {
    pub fn catalog(&self) -> Arc<SkillsManagement> {
        self.root
            .get_at(&dim_agent_capabilities::skills::management_key())
            .unwrap()
    }
    pub async fn session(&self, cwd: &Path, system_prompt: &str) -> Result<Session> {
        self.agent
            .create_session(
                SessionConfig {
                    cwd: cwd.to_string_lossy().into_owned(),
                    system_prompt: system_prompt.into(),
                    tools: Some(vec!["skill".into(), "gate".into()]),
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
    }
    pub async fn session_offering(&self, cwd: &Path, skills: &[&str]) -> Result<Session> {
        self.agent
            .create_session(
                SessionConfig {
                    cwd: cwd.to_string_lossy().into_owned(),
                    system_prompt: String::new(),
                    tools: Some(vec!["skill".into(), "gate".into()]),
                    skills: Some(skills.iter().map(|name| (*name).into()).collect()),
                    ..SessionConfig::default()
                },
                Default::default(),
            )
            .await
    }
}

pub struct Options {
    pub store: Option<Arc<MemoryTimelineStore>>,
    pub settings: Arc<dyn SkillSettings>,
    pub today: Arc<Mutex<String>>,
    pub timezone: &'static str,
    pub hold: Option<Arc<AssemblyHold>>,
    pub branch_hold: Option<Arc<BranchHold>>,
    pub opening_dispatch_hold: Option<Arc<OpeningDispatchHold>>,
    pub startup_timeout: Option<std::time::Duration>,
    pub probe: Option<Arc<LifecycleProbe>>,
    pub startup_fault: Option<Arc<StartupFault>>,
    pub instructions: Option<Arc<str>>,
    pub require_without_install: bool,
    pub clients: Option<SessionPresences>,
    pub execution: Option<Arc<ExecutionSettings>>,
    pub platform_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub prompt_settings: Option<Arc<PromptSettings>>,
    pub prompt_sources: Option<prompt_sources::PromptSourcesConfig>,
    pub missing_settings_hosts: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            store: None,
            settings: Arc::new(MemorySkillSettings::default()),
            today: Arc::new(Mutex::new("2026-09-30".into())),
            timezone: "Asia/Shanghai",
            hold: None,
            branch_hold: None,
            opening_dispatch_hold: None,
            startup_timeout: None,
            probe: None,
            startup_fault: None,
            instructions: None,
            require_without_install: false,
            clients: None,
            execution: None,
            platform_env: Vec::new(),
            prompt_settings: None,
            prompt_sources: None,
            missing_settings_hosts: false,
        }
    }
}

struct EnvironmentPartsPlugin {
    parts: Key<PartRegistry>,
    clients: bool,
    execution: bool,
}
impl EnvironmentPartsPlugin {
    fn new(names: &Names<'_>, clients: bool, execution: bool) -> rutis::Result<Self> {
        Ok(Self {
            parts: names.key()?,
            clients,
            execution,
        })
    }
}
impl DynPlugin for EnvironmentPartsPlugin {
    fn name(&self) -> &str {
        "EnvironmentParts"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a rutis::Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let parts = ctx.require_at(&self.parts)?;
            if self.clients {
                dim_agent_capabilities::agent_loop::environment_clients::register_parts(
                    ctx, &parts,
                )?;
            }
            if self.execution {
                dim_agent_capabilities::agent_loop::execution_prompt::register_parts(ctx, &parts)?;
            }
            Ok(Effect::Done)
        })
    }
}

pub async fn env(dirs: &Dirs, options: Options) -> Env {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(APP_SERVER_DEFAULT_FILTER)),
        )
        .with_writer(logs())
        .try_init();
    let mut facts = platform(&dirs.home);
    facts.env.extend(options.platform_env.clone());
    facts.timezone = Some(options.timezone.into());
    if let Some(execution) = options.execution.clone() {
        facts.execution = Some(execution.clone());
    }
    let host = HostPlatform::from_facts(facts).unwrap();
    let settings = options.settings.clone();
    let model = Arc::new(ScriptedModel::default());
    let gate = Arc::new(Gate::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    if let Some(timeout) = options.startup_timeout {
        builder.startup_timeout(timeout);
    }
    if let Some(store) = options.store {
        builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store));
    }
    if options.missing_settings_hosts {
        dim_agent_runtime::names::register::<PromptSettings>(builder.catalog_mut(), None);
    }
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model.clone())))
        .session_value(Arc::new(ToolHost::new(Arc::new(GateTools(gate.clone())))))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(PermissionRules::empty()))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(
                    dim_agent_capabilities::defaults::adapters::DefaultPrepareModelPlugin::new(
                        names,
                    )?,
                ))
            }),
        );
    defaults::install_with_prompt_capability(&mut builder, ModelProviderPlugin::new);
    let today = options.today.clone();
    let clock: prompt_sources::Today = Arc::new(move || today.lock().unwrap().clone());
    match options.prompt_sources {
        Some(config) => prompt_sources::install_with_config(
            &mut builder,
            clock,
            std::time::Duration::from_millis(10),
            config,
        ),
        None => prompt_sources::install_with_clock(
            &mut builder,
            clock,
            std::time::Duration::from_millis(10),
        ),
    }
    let (clients, execution) = (options.clients.is_some(), options.execution.is_some());
    if clients || execution {
        builder.plugin(move |names| {
            Ok(Box::new(EnvironmentPartsPlugin::new(
                names, clients, execution,
            )?))
        });
        if clients {
            builder
                .require_part(dim_agent_capabilities::agent_loop::environment_clients::BRANCH_PART);
        }
        if execution {
            builder.require_part(dim_agent_capabilities::agent_loop::execution_prompt::BRANCH_PART);
        }
    }
    if options.require_without_install {
        for part in ["Skills", "SkillsBranch"] {
            builder.require_part(part);
        }
    } else if let Some(instructions) = options.instructions {
        skills::install_with_config(&mut builder, skills::SkillsConfig::new(Some(instructions)));
    } else {
        skills::install(&mut builder);
    }
    if let Some(hold) = options.hold {
        builder.require_feature(
            Feature::new("AssemblyHold").session("AssemblyHold", move |_| {
                Ok(Box::new(AssemblyHoldPlugin(hold.clone())))
            }),
        );
    }
    if let Some(hold) = options.branch_hold {
        builder.require_feature(Feature::new("BranchHold").branch("BranchHold", move |_| {
            Ok(Box::new(BranchHoldPlugin(hold.clone())))
        }));
        builder.require_part("BranchHold");
    }
    if let Some(hold) = options.opening_dispatch_hold {
        builder.require_feature(Feature::new("OpeningDispatchHold").branch(
            "OpeningDispatchHold",
            move |names| {
                Ok(Box::new(OpeningDispatchHoldPlugin::new(
                    names,
                    hold.clone(),
                )?))
            },
        ));
        builder.require_part("OpeningDispatchHold");
    }
    if let Some(probe) = options.probe {
        builder.require_feature(
            Feature::new("LifecycleProbe").session("LifecycleProbe", move |names| {
                Ok(Box::new(LifecycleProbePlugin::new(names, probe.clone())?))
            }),
        );
    }
    if let Some(fault) = options.startup_fault {
        builder.require_feature(
            Feature::new("StartupFault").session("StartupFault", move |names| {
                Ok(Box::new(StartupFaultPlugin::new(names, fault.clone())?))
            }),
        );
    }
    let skill_settings = settings.clone();
    builder.plugin(move |names| {
        Ok(Box::new(SkillsCatalogPlugin::with_settings(
            names,
            skill_settings.clone(),
        )?))
    });
    let clients = options.clients.clone();
    let execution = options.execution.clone();
    let prompt_settings = options.prompt_settings.clone();
    let agent = MinimalHost::start_with(&builder, move |root, _| {
        root.provide_as::<HostPlatform>(Arc::new(host))?;
        if let Some(prompt_settings) = prompt_settings {
            root.provide_as::<PromptSettings>(prompt_settings)?;
        }
        if let Some(clients) = clients {
            root.provide_as::<Connection>(Arc::new(Connection::new(clients)))?;
        }
        if let Some(execution) = execution {
            root.provide_as::<ExecutionSettings>(execution)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    Env {
        root: agent.root().clone(),
        agent,
        model,
        gate,
        today: options.today,
        settings: options.settings,
    }
}

pub fn system_text(prompt: &SystemPrompt) -> String {
    match prompt {
        SystemPrompt::Text(text) => text.clone(),
        SystemPrompt::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                SystemPromptPart::Text { text, .. } => text.as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

pub async fn requests(session: &Session) -> Vec<Arc<ModelRequest>> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(data) => Some(data.request.clone()),
            _ => None,
        })
        .collect()
}

pub fn request_text(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.clone()),
                    MessagePart::ToolResult { content, .. } => match content {
                        ToolContent::Text(text) => Some(text.clone()),
                        ToolContent::Blocks(_) => None,
                    },
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn inputs(session: &Session) -> Vec<InputMessageData> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) => Some(data.clone()),
            _ => None,
        })
        .collect()
}

pub fn state_value(input: &InputMessageData, source: &str) -> Option<Option<String>> {
    let open = format!("<dim-state source=\"{source}\"");
    input.blocks.iter().find_map(|block| {
        let InputBlock::Raw { text, retire, .. } = block;
        let rest = text.strip_prefix(&open)?;
        if *retire {
            return Some(None);
        }
        let body = rest.strip_prefix('>')?.strip_suffix("</dim-state>")?;
        Some(Some(
            body.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        ))
    })
}

pub async fn tool_results(session: &Session) -> Vec<ToolResult> {
    chain_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(
                data.results
                    .iter()
                    .map(|item| item.result.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect()
}

pub fn result_text(result: &ToolResult) -> String {
    match &result.content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(_) => String::new(),
    }
}

pub async fn run(session: &Session, text: &str) {
    session
        .submit(text.into(), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
}

pub struct HoldingStore {
    memory: MemoryTimelineStore,
    selected: Mutex<Option<String>>,
    held: Mutex<Option<PublishCallback>>,
    read_branch: Mutex<Option<(String, usize)>>,
    next_branch_read: Mutex<Option<usize>>,
    gate: tokio::sync::Semaphore,
    reads: Mutex<Vec<(String, std::ops::RangeInclusive<u64>)>>,
    pub entered: Notify,
    pub read_entered: Notify,
}

impl Default for HoldingStore {
    fn default() -> Self {
        Self {
            memory: MemoryTimelineStore::default(),
            selected: Mutex::new(None),
            held: Mutex::new(None),
            read_branch: Mutex::new(None),
            next_branch_read: Mutex::new(None),
            gate: tokio::sync::Semaphore::new(0),
            reads: Mutex::new(Vec::new()),
            entered: Notify::new(),
            read_entered: Notify::new(),
        }
    }
}

impl HoldingStore {
    pub fn hold_next_configuration_on(&self, branch: &str) {
        *self.selected.lock().unwrap() = Some(branch.to_string());
    }
    pub fn hold_read_of(&self, branch: &str, nth: usize) {
        *self.read_branch.lock().unwrap() = Some((branch.to_string(), nth.max(1)));
    }
    pub fn hold_next_read_of(&self, branch: &str) {
        self.hold_read_of(branch, 1);
    }
    pub fn hold_read_of_the_next_branch(&self, nth: usize) {
        *self.next_branch_read.lock().unwrap() = Some(nth.max(1));
    }
    pub fn release(&self) {
        if let Some(publish) = self.held.lock().unwrap().take() {
            publish(Ok(()));
        }
    }
    pub fn release_read(&self) {
        self.gate.add_permits(1);
    }
    fn held(&self, branch: &str) -> bool {
        let mut selected = self.read_branch.lock().unwrap();
        let Some((_, skip)) = selected.as_mut().filter(|(held, _)| held == branch) else {
            return false;
        };
        if *skip > 1 {
            *skip -= 1;
            return false;
        }
        *selected = None;
        true
    }
    async fn enter_held_read(&self) {
        self.read_entered.notify_one();
        self.gate
            .acquire()
            .await
            .expect("the read gate stays open")
            .forget();
    }
    pub fn take(&self) -> Vec<(String, std::ops::RangeInclusive<u64>)> {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }
}

impl TimelineStore for HoldingStore {
    fn query<'a>(
        &'a self,
        scope: &'a dim_agent_runtime::TimelineReadScope,
        query: &'a dim_agent_runtime::QuerySpec,
        page: Option<&'a dim_agent_runtime::QueryPage>,
    ) -> dim_agent_runtime::BoxFuture<'a, dim_agent_runtime::Result<dim_agent_runtime::QueryResult>>
    {
        let hold = self.held(&scope.key.branch_id);
        self.reads.lock().unwrap().extend(
            scope
                .segments
                .iter()
                .map(|segment| (segment.branch_id.clone(), segment.from..=segment.through)),
        );
        Box::pin(async move {
            if hold {
                self.enter_held_read().await;
            }
            self.memory.query(scope, query, page).await
        })
    }

    fn create_session<'a>(
        &'a self,
        id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, Result<()>> {
        self.memory.create_session(id, config)
    }
    fn rollback_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        self.memory.rollback_session(id)
    }
    fn release_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<()>> {
        self.memory.release_session(id)
    }
    fn session_config<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<SessionConfig>>> {
        self.memory.session_config(id)
    }
    fn branches<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<StoredBranch>>> {
        self.memory.branches(id)
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, Result<u64>> {
        self.memory.head(key)
    }
    fn batch_end<'a>(&'a self, key: &'a TimelineKey, sequence: u64) -> BoxFuture<'a, Result<()>> {
        self.memory.batch_end(key, sequence)
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> Result<()> {
        if let Some(created) = events.iter().find_map(|event| match &event.event.kind {
            EventKind::BranchCreate(data) => Some(data.branch.clone()),
            _ => None,
        }) && let Some(nth) = self.next_branch_read.lock().unwrap().take()
        {
            self.hold_read_of(&created, nth);
        }
        let hold = {
            let mut selected = self.selected.lock().unwrap();
            let hold = selected.as_deref() == Some(key.branch_id.as_str())
                && events
                    .iter()
                    .any(|event| matches!(event.event.kind, EventKind::ContextConfigured(_)));
            if hold {
                selected.take();
            }
            hold
        };
        if !hold {
            return self.memory.append(key, events, publish);
        }
        self.memory.append(key, events, Box::new(|_| ()))?;
        *self.held.lock().unwrap() = Some(publish);
        self.entered.notify_one();
        Ok(())
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, Result<Option<TimelineTrace>>> {
        self.memory.trace(key, sequence)
    }
}
