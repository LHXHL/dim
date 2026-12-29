use crate::methods::ManagementMethods;
use crate::plugin_manager::session_typescript::{ForeignRuntime, RuntimeState, RuntimeStatus};
use dim_agent_capabilities::host_platform::toolchain::{InstalledToolchain, Toolchains};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::Disposer;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

const PINS: &str = include_str!("../../../../runtime/runtimes.json");
const NODE_PACKAGE: &str = include_str!("../../../../runtime/package.json");
const NODE_LOCK: &str = include_str!("../../../../runtime/package-lock.json");
const PYTHON_REQUIREMENTS: &str = include_str!("../../../../runtime/python-requirements.txt");
const NPM_CACHE: &str = ".npm-cache";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pins {
    node: Pin,
    python: Pin,
    uv: Pin,
    npm_registries: Vec<String>,
    python_indexes: Vec<String>,
}
#[derive(Deserialize)]
struct Pin {
    version: String,
    checksums: String,
    sources: Vec<String>,
    files: HashMap<String, String>,
}
#[derive(Clone, Debug)]
struct Archive {
    file: String,
    checksums: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Download,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Node,
    Python,
    Uv,
}
impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Node, Kind::Python, Kind::Uv];
    pub fn name(self) -> &'static str {
        match self {
            Kind::Node => "node",
            Kind::Python => "python",
            Kind::Uv => "uv",
        }
    }
    pub fn launches_runtime(self) -> bool {
        match self {
            Kind::Node | Kind::Python => true,
            Kind::Uv => false,
        }
    }
    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

#[derive(Clone, Debug)]
struct DownloadTarget {
    interpreter: PathBuf,
    archive: (Archive, PathBuf),
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub source: Source,
    pub auto: bool,
    pub version: String,
    pub interpreter: PathBuf,
    archive: Option<(Archive, PathBuf)>,
    fallback_download: Option<DownloadTarget>,
    sources: Vec<String>,
    pub packages: Option<PathBuf>,
    indexes: Vec<String>,
}
impl Plan {
    fn fallback_to_download(&self) -> Option<Self> {
        let fallback = self.fallback_download.as_ref()?;
        Some(Self {
            source: Source::Download,
            interpreter: fallback.interpreter.clone(),
            archive: Some(fallback.archive.clone()),
            fallback_download: None,
            ..self.clone()
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub path: OsString,
    pub node_mirror: Option<String>,
    pub python_mirror: Option<String>,
    pub uv_mirror: Option<String>,
    pub npm_registry: Option<String>,
    pub python_index: Option<String>,
}
impl Environment {
    fn variable(&self, variable: &str) -> Option<String> {
        let value = match variable {
            "DIMCODE_NODE_MIRROR" => self.node_mirror.as_ref(),
            "DIMCODE_PYTHON_MIRROR" => self.python_mirror.as_ref(),
            "DIMCODE_UV_MIRROR" => self.uv_mirror.as_ref(),
            "DIMCODE_NPM_REGISTRY" => self.npm_registry.as_ref(),
            "DIMCODE_PYTHON_INDEX" => self.python_index.as_ref(),
            _ => None,
        };
        value.filter(|value| !value.is_empty()).cloned()
    }
}

#[derive(Clone, Debug)]
pub struct Runtimes {
    root: PathBuf,
    home: PathBuf,
    environment: Option<Environment>,
    preset: Choices,
    node: Plan,
    python: Plan,
    uv: Plan,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub source: Option<Source>,
    pub auto: Option<bool>,
}

pub type Choices = BTreeMap<String, Choice>;

impl Runtimes {
    pub fn load(
        home: &Path,
        preset: &Choices,
        environment: Option<Environment>,
    ) -> Result<Self, String> {
        let root = home.join("runtimes");
        let user_file = root.join("config.json");
        let user = match std::fs::read(&user_file) {
            Ok(bytes) => serde_json::from_slice::<Choices>(&bytes)
                .map_err(|e| format!("{}: {e}", user_file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Choices::new(),
            Err(error) => return Err(format!("{}: {error}", user_file.display())),
        };
        for name in preset.keys().chain(user.keys()) {
            if Kind::parse(name).is_none() {
                return Err(format!("unknown runtime {name}"));
            }
        }
        Self::new(home, root, preset.clone(), environment, &user)
    }

    pub fn reload(&self) -> Result<Self, String> {
        Self::load(&self.home, &self.preset, self.environment.clone())
    }

    fn new(
        home: &Path,
        root: PathBuf,
        preset: Choices,
        environment: Option<Environment>,
        user: &Choices,
    ) -> Result<Self, String> {
        let pins: Pins = serde_json::from_str(PINS).expect("runtime/runtimes.json is valid");
        let platform = platform();
        let search = environment
            .as_ref()
            .map(|environment| environment.path.as_os_str());
        let mirror = |variable: &str| match &environment {
            Some(environment) => environment.variable(variable),
            None => std::env::var(variable)
                .ok()
                .filter(|value| !value.is_empty()),
        };
        let sources = |pin: &Pin, variable: &str| {
            mirror(variable)
                .map(|base| format!("{}/{{file}}", base.trim_end_matches('/')))
                .into_iter()
                .chain(pin.sources.iter().cloned())
                .map(|source| source.replace("{version}", &pin.version))
                .collect::<Vec<_>>()
        };
        let registries: Vec<String> = mirror("DIMCODE_NPM_REGISTRY")
            .into_iter()
            .chain(pins.npm_registries.iter().cloned())
            .collect();
        let indexes: Vec<String> = mirror("DIMCODE_PYTHON_INDEX")
            .into_iter()
            .chain(pins.python_indexes.iter().cloned())
            .collect();
        let digest = |parts: &[&str]| {
            let mut hash = Sha256::new();
            parts.iter().for_each(|part| hash.update(part.as_bytes()));
            hex(&hash.finalize())[..16].to_owned()
        };
        let records = read_records(&root.join("runtimes.json"));
        let plan =
            |kind: Kind, packages: Option<PathBuf>, indexes: Vec<String>| -> Result<Plan, String> {
                let name = kind.name();
                let (pin, directory, program, mirror_variable) = match kind {
                    Kind::Node => (
                        &pins.node,
                        format!("node-v{}-{platform}", pins.node.version),
                        "node",
                        "DIMCODE_NODE_MIRROR",
                    ),
                    Kind::Python => (
                        &pins.python,
                        format!("python-{}-{platform}", pins.python.version),
                        if cfg!(windows) { "python" } else { "python3" },
                        "DIMCODE_PYTHON_MIRROR",
                    ),
                    Kind::Uv => (
                        &pins.uv,
                        format!("uv-{}-{platform}", pins.uv.version),
                        "uv",
                        "DIMCODE_UV_MIRROR",
                    ),
                };
                let directory = root.join(directory);
                let interpreter = if cfg!(windows) {
                    directory.join(format!("{program}.exe"))
                } else if kind.launches_runtime() {
                    directory.join("bin").join(program)
                } else {
                    directory.join(program)
                };
                let archive = pin.files.get(&platform).map(|file| {
                    (
                        Archive {
                            file: file.clone(),
                            checksums: pin.checksums.replace("{version}", &pin.version),
                        },
                        directory,
                    )
                });
                let defaults = preset.get(name).copied().unwrap_or_default();
                let user = user.get(name).copied().unwrap_or_default();
                let mut plan = Plan {
                    source: Source::Download,
                    auto: user.auto.or(defaults.auto).unwrap_or(false),
                    version: pin.version.clone(),
                    interpreter,
                    archive,
                    fallback_download: None,
                    sources: sources(pin, mirror_variable),
                    packages,
                    indexes,
                };
                let configured = user.source.or(defaults.source);
                let record = records.get(name);
                let recorded_download =
                    record.is_some_and(|record| record.source == Source::Download);
                let system = match configured {
                    Some(Source::Download) => None,
                    Some(Source::System) => Some(
                        which(program, search)
                            .unwrap_or_else(|| root.join(format!("no-system-{name}"))),
                    ),
                    None if recorded_download => None,
                    None => which(program, search),
                };
                if let Some(interpreter) = system {
                    let fallback = (configured.is_none() && record.is_none())
                        .then(|| {
                            plan.archive.take().map(|archive| DownloadTarget {
                                interpreter: plan.interpreter.clone(),
                                archive,
                            })
                        })
                        .flatten();
                    plan.source = Source::System;
                    plan.interpreter = interpreter;
                    plan.archive = None;
                    plan.fallback_download = fallback;
                } else if plan.archive.is_none() {
                    return Err(format!("no {name} download for {platform}"));
                }
                Ok(plan)
            };
        let node = plan(
            Kind::Node,
            Some(root.join(format!(
                "node-packages-{}",
                digest(&[NODE_PACKAGE, NODE_LOCK])
            ))),
            registries,
        )?;
        let python = plan(
            Kind::Python,
            Some(root.join(format!(
                "python-packages-{}",
                digest(&[PYTHON_REQUIREMENTS])
            ))),
            indexes,
        )?;
        let uv = plan(Kind::Uv, None, vec![])?;
        Ok(Self {
            root,
            home: home.to_owned(),
            environment,
            preset,
            node,
            python,
            uv,
        })
    }

    pub fn plan(&self, kind: Kind) -> &Plan {
        match kind {
            Kind::Node => &self.node,
            Kind::Python => &self.python,
            Kind::Uv => &self.uv,
        }
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn js_runtime(&self) -> PathBuf {
        self.node
            .packages
            .as_ref()
            .expect("Node has a packages directory")
            .join("node_modules/@arcships/rutis-runtime")
    }
    pub fn anchor(&self) -> PathBuf {
        self.node
            .packages
            .as_ref()
            .expect("Node has a packages directory")
            .join("package.json")
    }
    fn record_file(&self) -> PathBuf {
        self.root.join("runtimes.json")
    }
    fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }
}

fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn which(program: &str, search: Option<&OsStr>) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_owned()
    };
    let path = match search {
        Some(path) => path.to_owned(),
        None => std::env::var_os("PATH")?,
    };
    std::env::split_paths(&path).find_map(|directory| {
        let candidate = directory.join(&file);
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            std::path::absolute(&candidate).ok()?
        };
        let metadata = candidate.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
        Some(candidate)
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Record {
    source: Source,
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    packages: Option<String>,
}
impl Record {
    fn of(plan: &Plan, version: &str, sha256: Option<String>) -> Self {
        Self {
            source: plan.source,
            version: version.to_owned(),
            sha256,
            packages: plan.packages.as_ref().and_then(|packages| {
                packages
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            }),
        }
    }
}

fn read_records(path: &Path) -> BTreeMap<String, Record> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn is_installed(kind: Kind, plan: &Plan, version: &str, record: Option<&Record>) -> bool {
    record.is_some_and(|record| *record == Record::of(plan, version, record.sha256.clone()))
        && plan
            .archive
            .as_ref()
            .is_none_or(|(_, directory)| directory.is_dir())
        && plan
            .packages
            .as_ref()
            .is_none_or(|packages| packages.is_dir())
        && (kind.launches_runtime() || plan.interpreter.is_file())
}

fn installed_toolchain(
    kind: Kind,
    plan: &Plan,
    record: Option<&Record>,
) -> Option<InstalledToolchain> {
    let (_, root) = plan.archive.as_ref()?;
    if !is_installed(kind, plan, &plan.version, record) {
        return None;
    }
    Some(InstalledToolchain {
        bin: plan.interpreter.parent()?.to_path_buf(),
        root: root.clone(),
    })
}

const EXTERNALLY_MANAGED: &str = "[externally-managed]\nError=This Python runtime is managed by Dim and is replaced when Dim updates it. Create a virtual environment (python3 -m venv .venv) or use uv for project packages.\n";

fn python_stdlib(plan: &Plan) -> Option<PathBuf> {
    if cfg!(windows) {
        return Some(PathBuf::from("Lib"));
    }
    let minor = plan.version.split('.').nth(1)?;
    Some(PathBuf::from("lib").join(format!("python3.{minor}")))
}

fn externally_managed(plan: &Plan) -> Option<PathBuf> {
    let (_, directory) = plan.archive.as_ref()?;
    Some(
        directory
            .join(python_stdlib(plan)?)
            .join("EXTERNALLY-MANAGED"),
    )
}

fn create_externally_managed(marker: &Path) -> Result<(), String> {
    if marker.is_file() {
        return Ok(());
    }
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    std::fs::write(marker, EXTERNALLY_MANAGED)
        .map_err(|error| format!("{}: {error}", marker.display()))
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RuntimeEntry {
    pub name: &'static str,
    pub source: Source,
    pub auto: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

enum Step {
    Busy,
    Keep,
    Acquire,
    Restart(Option<Disposer>, bool),
}

enum State {
    Off,
    Acquiring,
    Failed(String),
    Provided(Option<Disposer>),
    Installed,
}

struct Watch {
    connection: String,
    takeover: CancellationToken,
}

fn watch_item(seq: u64, mut data: Map<String, Value>) -> Value {
    data.insert("seq".into(), seq.into());
    Value::Object(data)
}

fn runtime_item(name: &'static str) -> Map<String, Value> {
    let mut data = Map::new();
    data.insert("kind".into(), Value::from("runtime"));
    data.insert("name".into(), Value::from(name));
    data
}

#[derive(Debug)]
pub struct PackagesError {
    pub code: &'static str,
    pub message: String,
}
impl PackagesError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for PackagesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

pub struct RuntimeService {
    runtimes: Mutex<Arc<Runtimes>>,
    plans: Mutex<[Plan; 3]>,
    config: Mutex<()>,
    local: Mutex<[Option<ForeignRuntime>; 3]>,
    states: Mutex<[State; 3]>,
    pending_persist_auto: Mutex<[bool; 3]>,
    persist_errors: Mutex<[Option<String>; 3]>,
    versions: Mutex<[Option<String>; 3]>,
    record: tokio::sync::Mutex<()>,
    ctx: Ctx,
    stop: CancellationToken,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    changes: broadcast::Sender<&'static str>,
    watchers: Mutex<HashMap<String, Arc<Watch>>>,
}
impl RuntimeService {
    fn index(kind: Kind) -> usize {
        kind as usize
    }
    fn changed(&self, name: &'static str) {
        let _ = self.changes.send(name);
    }
    fn register(&self, connection: &str) -> Arc<Watch> {
        let watch = Arc::new(Watch {
            connection: connection.to_owned(),
            takeover: CancellationToken::new(),
        });
        let previous = self
            .watchers
            .lock()
            .unwrap()
            .insert(connection.to_owned(), watch.clone());
        if let Some(previous) = previous {
            previous.takeover.cancel();
        }
        watch
    }
    fn forget(&self, watch: &Arc<Watch>) {
        let mut watchers = self.watchers.lock().unwrap();
        if watchers
            .get(&watch.connection)
            .is_some_and(|current| Arc::ptr_eq(current, watch))
        {
            watchers.remove(&watch.connection);
        }
    }
    pub fn list(&self) -> Vec<RuntimeEntry> {
        let records = read_records(&self.runtimes.lock().unwrap().record_file());
        let plans = self.plans.lock().unwrap().clone();
        let states = self.states.lock().unwrap();
        let persist_errors = self.persist_errors.lock().unwrap();
        let versions = self.versions.lock().unwrap();
        Kind::ALL
            .into_iter()
            .map(|kind| {
                let index = Self::index(kind);
                let plan = &plans[index];
                let version = match plan.source {
                    Source::Download => Some(plan.version.clone()),
                    Source::System => versions[index].clone(),
                };
                let installed = version.as_deref().is_some_and(|version| {
                    is_installed(kind, plan, version, records.get(kind.name()))
                });
                let (status, mut reason) = match &states[index] {
                    State::Off => ("off", None),
                    State::Acquiring => ("acquiring", None),
                    State::Failed(reason) => ("failed", Some(reason.clone())),
                    State::Installed if installed => ("ready", None),
                    State::Installed => ("off", None),
                    State::Provided(_) => match self.status(kind) {
                        RuntimeState::Starting => ("starting", None),
                        RuntimeState::Ready => ("ready", None),
                        RuntimeState::Down(reason) => ("down", Some(reason)),
                    },
                };
                let mut path = None;
                if installed {
                    match plan.interpreter.to_str() {
                        Some(interpreter) => path = Some(interpreter.to_owned()),
                        None => {
                            let unrepresentable = "the interpreter path is not valid UTF-8";
                            reason = Some(match reason.take() {
                                Some(reason) => format!("{reason}; {unrepresentable}"),
                                None => unrepresentable.to_owned(),
                            });
                        }
                    }
                }
                if let Some(persist_error) = &persist_errors[index] {
                    reason = Some(match reason.take() {
                        Some(reason) => format!("{reason}; {persist_error}"),
                        None => persist_error.clone(),
                    });
                }
                RuntimeEntry {
                    name: kind.name(),
                    source: plan.source,
                    auto: plan.auto,
                    version,
                    path,
                    status,
                    reason,
                }
            })
            .collect()
    }

    pub fn toolchains(&self) -> Vec<InstalledToolchain> {
        let records = read_records(&self.runtimes.lock().unwrap().record_file());
        let plans = self.plans.lock().unwrap().clone();
        Kind::ALL
            .into_iter()
            .filter_map(|kind| {
                installed_toolchain(kind, &plans[Self::index(kind)], records.get(kind.name()))
            })
            .collect()
    }

    fn status(&self, kind: Kind) -> RuntimeState {
        let row = self.local.lock().unwrap()[Self::index(kind)]
            .as_ref()
            .map(|runtime| runtime.row);
        row.map_or(RuntimeState::Starting, |row| {
            self.ctx
                .get_at(&RuntimeStatus::key(row))
                .map_or(RuntimeState::Starting, |status| status.state())
        })
    }

    fn provide(self: &Arc<Self>, kind: Kind) -> State {
        if !kind.launches_runtime() {
            return State::Installed;
        }
        let runtime = self.local.lock().unwrap()[Self::index(kind)]
            .clone()
            .expect("a launching kind has a launch command");
        let status = runtime.launch.status().subscribe();
        match self
            .ctx
            .provide_at(runtime.command.clone(), runtime.launch.clone())
        {
            Ok(provided) => {
                self.forward_status(kind, status);
                State::Provided(Some(provided))
            }
            Err(error) => State::Failed(error.to_string()),
        }
    }

    fn forward_status(self: &Arc<Self>, kind: Kind, mut status: watch::Receiver<RuntimeState>) {
        let service = self.clone();
        let stop = self.stop.clone();
        let forwarded = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    changed = status.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        service.changed(kind.name());
                    }
                }
            }
        });
        self.tasks.lock().unwrap().push(forwarded);
    }

    pub fn install(self: &Arc<Self>, kind: Kind) -> Result<(), String> {
        self.install_inner(kind, false)
    }

    pub fn install_persisting_auto(self: &Arc<Self>, kind: Kind) -> Result<(), String> {
        self.install_inner(kind, true)
    }

    fn install_inner(self: &Arc<Self>, kind: Kind, persist_auto: bool) -> Result<(), String> {
        let fresh = self.runtimes.lock().unwrap().reload()?.plan(kind).clone();
        let index = Self::index(kind);
        let step = {
            let mut states = self.states.lock().unwrap();
            let plan = self.plans.lock().unwrap()[index].clone();
            let changed = plan.source != fresh.source;
            let records = read_records(&self.runtimes.lock().unwrap().record_file());
            let version = match plan.source {
                Source::Download => Some(plan.version.clone()),
                Source::System => self.versions.lock().unwrap()[index].clone(),
            };
            let installed = version.as_deref().is_some_and(|version| {
                is_installed(kind, &plan, version, records.get(kind.name()))
            });
            let step = match &mut states[index] {
                State::Acquiring | State::Provided(None) => Step::Busy,
                State::Provided(provided) => {
                    let down = matches!(self.status(kind), RuntimeState::Down(_));
                    if changed {
                        Step::Restart(provided.take(), true)
                    } else if down {
                        Step::Restart(provided.take(), false)
                    } else {
                        Step::Keep
                    }
                }
                State::Off | State::Failed(_) => {
                    states[index] = State::Acquiring;
                    Step::Acquire
                }
                State::Installed => {
                    if changed || !installed {
                        states[index] = State::Acquiring;
                        Step::Restart(None, true)
                    } else {
                        Step::Keep
                    }
                }
            };
            if persist_auto && !matches!(step, Step::Keep) {
                self.pending_persist_auto.lock().unwrap()[index] = true;
            }
            if !matches!(step, Step::Busy) {
                let mut plans = self.plans.lock().unwrap();
                plans[index] = fresh;
                let runtimes = self.runtimes.lock().unwrap().clone();
                self.local.lock().unwrap()[index] = launch(kind, &plans[index], &runtimes);
            }
            step
        };
        if matches!(step, Step::Busy) {
            return Ok(());
        }
        if matches!(step, Step::Keep) {
            if persist_auto && !self.plans.lock().unwrap()[index].auto {
                self.persist_auto(kind)?;
            }
            self.changed(kind.name());
            return Ok(());
        }
        self.changed(kind.name());
        let service = self.clone();
        match step {
            Step::Busy | Step::Keep => Ok(()),
            Step::Acquire => {
                let task = tokio::spawn(async move {
                    let outcome = service.acquired(kind).await;
                    service.finish_install(kind, outcome).await;
                });
                self.tasks.lock().unwrap().push(task);
                Ok(())
            }
            Step::Restart(disposed, acquire) => {
                let task = tokio::spawn(async move {
                    if let Some(disposed) = disposed
                        && let Err(error) = disposed.dispose().await
                    {
                        tracing::warn!(runtime = kind.name(), %error, "runtime command withdrawal failed");
                    }
                    let outcome = if acquire {
                        service.acquired(kind).await
                    } else {
                        Some(service.provide(kind))
                    };
                    service.finish_install(kind, outcome).await;
                });
                self.tasks.lock().unwrap().push(task);
                Ok(())
            }
        }
    }

    async fn finish_install(self: &Arc<Self>, kind: Kind, outcome: Option<State>) {
        let index = Self::index(kind);
        let Some(next) = outcome else {
            let mut states = self.states.lock().unwrap();
            self.pending_persist_auto.lock().unwrap()[index] = false;
            states[index] = State::Acquiring;
            drop(states);
            self.changed(kind.name());
            return;
        };
        if matches!(next, State::Failed(_)) {
            let mut states = self.states.lock().unwrap();
            self.pending_persist_auto.lock().unwrap()[index] = false;
            states[index] = next;
            drop(states);
            self.changed(kind.name());
            return;
        }
        let mut next = Some(next);
        loop {
            let need_persist = {
                let mut states = self.states.lock().unwrap();
                let mut pending = self.pending_persist_auto.lock().unwrap();
                if pending[index] {
                    pending[index] = false;
                    true
                } else {
                    states[index] = next.take().expect("install state set once");
                    false
                }
            };
            if !need_persist {
                break;
            }
            if let Err(error) = self.persist_auto(kind) {
                tracing::warn!(
                    runtime = kind.name(),
                    %error,
                    "runtime auto-start was not persisted"
                );
                let mut states = self.states.lock().unwrap();
                self.pending_persist_auto.lock().unwrap()[index] = false;
                self.persist_errors.lock().unwrap()[index] =
                    Some(format!("auto-start was not persisted: {error}"));
                states[index] = next.take().expect("install state set once");
                break;
            }
        }
        self.changed(kind.name());
    }

    fn persist_auto(&self, kind: Kind) -> Result<(), String> {
        let _guard = self.config.lock().unwrap();
        let path = self.runtimes.lock().unwrap().config_file();
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .map_err(|e| format!("{}: {e}", directory.display()))?;
        }
        let mut user: Choices = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Choices::new(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let choice = user.entry(kind.name().to_owned()).or_default();
        if choice.auto != Some(true) {
            choice.auto = Some(true);
            let bytes = serde_json::to_vec_pretty(&user).map_err(|e| e.to_string())?;
            let partial = sibling(&path, &format!(".partial-{}", std::process::id()));
            std::fs::write(&partial, bytes)
                .and_then(|()| std::fs::rename(&partial, &path))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        self.plans.lock().unwrap()[Self::index(kind)].auto = true;
        self.persist_errors.lock().unwrap()[Self::index(kind)] = None;
        Ok(())
    }

    pub async fn install_packages(
        self: &Arc<Self>,
        dir: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), PackagesError> {
        if cancel.is_cancelled() {
            return Err(PackagesError::new("cancelled", "the call was cancelled"));
        }
        let index = Self::index(Kind::Node);
        let mut changes = self.changes.subscribe();
        if !matches!(self.states.lock().unwrap()[index], State::Provided(_)) {
            self.install(Kind::Node)
                .map_err(|error| PackagesError::new("node_unavailable", error))?;
        }
        loop {
            let failed = match &self.states.lock().unwrap()[index] {
                State::Provided(_) => break,
                State::Failed(reason) => Some(reason.clone()),
                _ => None,
            };
            if let Some(reason) = failed {
                return Err(PackagesError::new("node_unavailable", reason));
            }
            tokio::select! {
                () = cancel.cancelled() => {
                    return Err(PackagesError::new(
                        "cancelled",
                        "Node was still being acquired",
                    ));
                }
                changed = changes.recv() => {
                    if matches!(changed, Err(broadcast::error::RecvError::Closed)) {
                        return Err(PackagesError::new(
                            "node_unavailable",
                            "RuntimeManager stopped while Node was being acquired",
                        ));
                    }
                }
            }
        }
        let plan = self.plans.lock().unwrap()[index].clone();
        let npm = npm_cli(&plan.interpreter);
        if !npm.is_file() {
            return Err(PackagesError::new(
                "npm_unavailable",
                format!("no npm at {}", npm.display()),
            ));
        }
        let cache = dir.join(NPM_CACHE);
        let installed = tokio::select! {
            installed = install_locked(&plan, dir, &cache) => Some(installed),
            () = cancel.cancelled() => None,
        };
        let _ = std::fs::remove_dir_all(&cache);
        match installed {
            None => Err(PackagesError::new(
                "cancelled",
                format!("npm ci in {} was cancelled", dir.display()),
            )),
            Some(Ok(())) => Ok(()),
            Some(Err(reason)) => Err(PackagesError::new("install_failed", reason)),
        }
    }

    pub fn configure(
        self: &Arc<Self>,
        kind: Kind,
        source: Option<Source>,
        auto: Option<bool>,
    ) -> Result<(), String> {
        if source.is_none() && auto.is_none() {
            return Ok(());
        }
        let _guard = self.config.lock().unwrap();
        let index = Self::index(kind);
        if matches!(
            self.states.lock().unwrap()[index],
            State::Acquiring | State::Provided(None)
        ) {
            return Err(format!(
                "{} is being acquired; change its configuration when that settles",
                kind.name()
            ));
        }
        let path = self.runtimes.lock().unwrap().config_file();
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .map_err(|e| format!("{}: {e}", directory.display()))?;
        }
        let mut user: Choices = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Choices::new(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let choice = user.entry(kind.name().to_owned()).or_default();
        if source.is_some() {
            choice.source = source;
        }
        if auto.is_some() {
            choice.auto = auto;
        }
        let bytes = serde_json::to_vec_pretty(&user).map_err(|e| e.to_string())?;
        let partial = sibling(&path, &format!(".partial-{}", std::process::id()));
        std::fs::write(&partial, bytes)
            .and_then(|()| std::fs::rename(&partial, &path))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let skip_acquire = source.is_none()
            && auto == Some(false)
            && matches!(
                self.states.lock().unwrap()[index],
                State::Off | State::Failed(_)
            );
        self.persist_errors.lock().unwrap()[index] = None;
        if skip_acquire {
            let fresh = self.runtimes.lock().unwrap().reload()?.plan(kind).clone();
            self.plans.lock().unwrap()[index] = fresh;
            self.changed(kind.name());
            return Ok(());
        }
        self.changed(kind.name());
        self.install(kind)
    }

    async fn acquired(self: &Arc<Self>, kind: Kind) -> Option<State> {
        let result = tokio::select! {
            result = self.acquire(kind) => result,
            _ = self.stop.cancelled() => return None,
        };
        Some(match result {
            Ok(version) => {
                self.versions.lock().unwrap()[Self::index(kind)] = Some(version);
                self.provide(kind)
            }
            Err(reason) => {
                tracing::warn!(runtime = kind.name(), %reason, "runtime acquisition failed");
                State::Failed(reason)
            }
        })
    }

    async fn acquire(&self, kind: Kind) -> Result<String, String> {
        let index = Self::index(kind);
        let runtimes = self.runtimes.lock().unwrap().clone();
        let mut plan = self.plans.lock().unwrap()[index].clone();
        let mut fallback_reason = None;
        let version = match plan.source {
            Source::Download => plan.version.clone(),
            Source::System => match check_system(kind, &plan.interpreter).await {
                Ok(version) => version,
                Err(reason) => {
                    if let Some(fallback) = plan.fallback_to_download() {
                        tracing::info!(
                            runtime = kind.name(),
                            %reason,
                            "system runtime incompatible; falling back to managed download"
                        );
                        {
                            let mut plans = self.plans.lock().unwrap();
                            plans[index] = fallback.clone();
                            self.local.lock().unwrap()[index] =
                                launch(kind, &plans[index], &runtimes);
                        }
                        self.changed(kind.name());
                        plan = fallback;
                        fallback_reason = Some(reason);
                        plan.version.clone()
                    } else {
                        return Err(system_recovery(kind, reason));
                    }
                }
            },
        };
        self.acquire_plan(kind, &runtimes, &plan, &version)
            .await
            .map_err(|reason| match &fallback_reason {
                Some(system_reason) => {
                    format!("{system_reason}; managed download failed: {reason}")
                }
                None => reason,
            })?;
        Ok(version)
    }

    async fn acquire_plan(
        &self,
        kind: Kind,
        runtimes: &Runtimes,
        plan: &Plan,
        version: &str,
    ) -> Result<(), String> {
        let with_recovery = |reason| match plan.source {
            Source::Download => reason,
            Source::System => system_recovery(kind, reason),
        };
        let marker = (kind == Kind::Python)
            .then(|| externally_managed(plan))
            .flatten();
        let installed = is_installed(
            kind,
            plan,
            version,
            read_records(&runtimes.record_file()).get(kind.name()),
        );
        if installed {
            if let Some(marker) = &marker
                && let Err(error) = create_externally_managed(marker)
            {
                tracing::warn!(runtime = kind.name(), %error, "externally-managed marker not written");
            }
            return Ok(());
        }
        std::fs::create_dir_all(&runtimes.root).map_err(|e| e.to_string())?;
        let sha256 = match &plan.archive {
            Some((archive, directory)) => {
                let client = client()?;
                let sha256 = checksum(&client, archive).await?;
                let present = if kind.launches_runtime() {
                    directory.is_dir()
                } else {
                    plan.interpreter.is_file()
                };
                if !present {
                    if directory.is_dir() {
                        std::fs::remove_dir_all(directory)
                            .map_err(|e| format!("{}: {e}", directory.display()))?;
                    }
                    let relative = marker
                        .as_deref()
                        .and_then(|marker| marker.strip_prefix(directory).ok())
                        .map(Path::to_path_buf);
                    download(
                        &client,
                        &plan.sources,
                        &archive.file,
                        &sha256,
                        directory,
                        relative,
                    )
                    .await?;
                }
                Some(sha256)
            }
            None => None,
        };
        let record = Record::of(plan, version, sha256);
        if let Some(packages) = &plan.packages
            && !packages.is_dir()
        {
            match kind {
                Kind::Node => npm_ci(plan, packages).await,
                Kind::Python => pip_install(plan, packages).await,
                Kind::Uv => unreachable!("a tool has no packages"),
            }
            .map_err(with_recovery)?;
        }
        if let Some(marker) = &marker
            && let Err(error) = create_externally_managed(marker)
        {
            tracing::warn!(runtime = kind.name(), %error, "externally-managed marker not written");
        }
        let _guard = self.record.lock().await;
        let path = runtimes.record_file();
        let mut records = read_records(&path);
        records.insert(kind.name().to_owned(), record);
        let bytes = serde_json::to_vec_pretty(&records).expect("records serialize");
        let partial = sibling(&path, ".partial");
        std::fs::write(&partial, bytes)
            .and_then(|()| std::fs::rename(&partial, &path))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(())
    }
}

fn system_recovery(kind: Kind, reason: String) -> String {
    format!(
        "{reason}\nTo use a managed download, run `dimcode runtime config {} --source download` or select Download in your client's Runtime settings.",
        kind.name()
    )
}

fn launch(kind: Kind, plan: &Plan, runtimes: &Runtimes) -> Option<ForeignRuntime> {
    if !kind.launches_runtime() {
        return None;
    }
    Some(match kind {
        Kind::Node => {
            ForeignRuntime::node(&plan.interpreter, &runtimes.js_runtime(), runtimes.anchor())
        }
        Kind::Python => ForeignRuntime::python(
            &plan.interpreter,
            plan.packages.as_deref(),
            runtimes.home().join("plugins").join(".python"),
        ),
        Kind::Uv => unreachable!("a tool launches no runtime"),
    })
}

fn launch_command(
    kind: Kind,
    node: &ForeignRuntime,
    python: &ForeignRuntime,
) -> Option<ForeignRuntime> {
    if !kind.launches_runtime() {
        return None;
    }
    Some(match kind {
        Kind::Node => node.clone(),
        Kind::Python => python.clone(),
        Kind::Uv => unreachable!("a tool launches no runtime"),
    })
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

const TIMEOUT: Duration = Duration::from_secs(60);

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}

async fn checksum(client: &reqwest::Client, archive: &Archive) -> Result<String, String> {
    let text = client
        .get(&archive.checksums)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("{}: {e}", archive.checksums))?
        .text()
        .await
        .map_err(|e| format!("{}: {e}", archive.checksums))?;
    text.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find(|(_, name)| name.trim().trim_start_matches('*') == archive.file)
        .map(|(digest, _)| digest.to_ascii_lowercase())
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            format!(
                "{} lists no SHA-256 for {}",
                archive.checksums, archive.file
            )
        })
}

async fn download(
    client: &reqwest::Client,
    sources: &[String],
    file: &str,
    sha256: &str,
    directory: &Path,
    marker: Option<PathBuf>,
) -> Result<(), String> {
    let partial = sibling(directory, ".partial");
    let archive = sibling(directory, ".download");
    let mut errors = Vec::new();
    for source in sources {
        let url = source.replace("{file}", &file.replace('+', "%2B"));
        match fetch(client, &url, &archive, sha256).await {
            Ok(()) => {
                errors.clear();
                break;
            }
            Err(error) => errors.push(format!("{url}: {error}")),
        }
    }
    if !errors.is_empty() || sources.is_empty() {
        let _ = std::fs::remove_file(&archive);
        return Err(format!("{file} not acquired: {}", errors.join("; ")));
    }
    let _ = std::fs::remove_dir_all(&partial);
    let name = file.to_owned();
    let (from, to) = (archive.clone(), partial.clone());
    let unpacked = tokio::task::spawn_blocking(move || -> Result<(), String> {
        unpack(&name, &from, &to)?;
        if let Some(marker) = marker {
            create_externally_managed(&to.join(marker))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&archive);
    if let Err(error) = unpacked {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("{file}: {error}"));
    }
    std::fs::rename(&partial, directory).map_err(|e| format!("{}: {e}", directory.display()))
}

async fn fetch(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    expected: &str,
) -> Result<(), String> {
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let mut out = tokio::fs::File::create(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        hash.update(&chunk);
        out.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    out.flush().await.map_err(|e| e.to_string())?;
    drop(out);
    let actual = hex(&hash.finalize());
    if actual != expected {
        let _ = std::fs::remove_file(path);
        return Err(format!(
            "SHA-256 {actual} does not match the published {expected}"
        ));
    }
    Ok(())
}

fn unpack(name: &str, archive: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let inside = |path: &Path| -> Result<PathBuf, String> {
        if !path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(format!("refusing archive path {}", path.display()));
        }
        Ok(path.components().skip(1).collect())
    };
    if name.ends_with(".zip") {
        return unzip(archive, into);
    }
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let relative = inside(&path)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let destination = into.join(&relative);
        let kind = entry.header().entry_type();
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        match kind {
            tar::EntryType::Directory => {
                std::fs::create_dir_all(&destination).map_err(|e| e.to_string())?
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mut out = std::fs::File::create(&destination).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = entry.header().mode().map_err(|e| e.to_string())? & 0o755;
                    std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
            }
            tar::EntryType::Symlink | tar::EntryType::Link => {
                let target = entry
                    .link_name()
                    .map_err(|e| e.to_string())?
                    .ok_or("a link without a target")?
                    .into_owned();
                let resolved = if kind == tar::EntryType::Symlink {
                    relative.parent().unwrap_or(Path::new("")).join(&target)
                } else {
                    inside(&target)?
                };
                let mut depth = 0i32;
                for component in resolved.components() {
                    depth += match component {
                        Component::Normal(_) => 1,
                        Component::ParentDir => -1,
                        Component::CurDir => 0,
                        _ => return Err(format!("refusing link {}", path.display())),
                    };
                    if depth < 0 {
                        return Err(format!("refusing link {}", path.display()));
                    }
                }
                if kind == tar::EntryType::Link {
                    std::fs::copy(into.join(&resolved), &destination).map_err(|e| e.to_string())?;
                } else {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&target, &destination).map_err(|e| e.to_string())?;
                    #[cfg(windows)]
                    std::fs::copy(into.join(&resolved), &destination).map_err(|e| e.to_string())?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn unzip(archive: &Path, into: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut names = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|e| e.to_string())?;
        let raw = String::from_utf8_lossy(entry.name_raw()).replace('\\', "/");
        if entry.enclosed_name().is_none() {
            return Err(format!("refusing archive path {raw}"));
        }
        names.push(raw);
    }
    let strip = wrapped(&names);
    for (index, raw) in names.into_iter().enumerate() {
        let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
        let path = PathBuf::from(&raw);
        if entry.is_symlink() {
            return Err(format!("refusing link {}", path.display()));
        }
        if !path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(format!("refusing archive path {raw}"));
        }
        let relative: PathBuf = if strip {
            path.components().skip(1).collect()
        } else {
            path
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        let destination = into.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&destination).map_err(|e| e.to_string())?;
        } else if entry.is_file() {
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = std::fs::File::create(&destination).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    &destination,
                    std::fs::Permissions::from_mode(mode & 0o755),
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn wrapped(names: &[String]) -> bool {
    let mut top: Option<std::ffi::OsString> = None;
    let mut nested = false;
    for name in names {
        let mut components = Path::new(name).components();
        let Some(Component::Normal(first)) = components.next() else {
            return false;
        };
        let first = first.to_os_string();
        if top.as_ref().is_some_and(|known| known != &first) {
            return false;
        }
        if top.is_none() {
            top = Some(first);
        }
        nested |= components.next().is_some();
    }
    top.is_some() && nested
}

async fn run(mut command: tokio::process::Command, what: &str) -> Result<String, String> {
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("{what}: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy_owned(output.stdout));
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = text.lines().rev().take(5).collect();
    Err(format!(
        "{what}: {}: {}",
        output.status,
        tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
    ))
}

async fn check_system(kind: Kind, interpreter: &Path) -> Result<String, String> {
    let mut command = tokio::process::Command::new(interpreter);
    let (minimum, accepts): (&str, fn(u32, u32) -> bool) = match kind {
        Kind::Node => {
            command.arg("--version");
            ("22.19", |major, minor| {
                major > 23 || (major == 23 && minor >= 11) || (major == 22 && minor >= 19)
            })
        }
        Kind::Python => {
            command.args(["-c", "import sys; print('%d.%d.%d' % sys.version_info[:3])"]);
            ("3.12", |major, minor| {
                major > 3 || (major == 3 && minor >= 12)
            })
        }
        Kind::Uv => {
            command.arg("--version");
            ("0.11", |major, minor| {
                major > 0 || (major == 0 && minor >= 11)
            })
        }
    };
    if !interpreter.is_file() {
        return Err(format!("no {} interpreter on PATH", kind.name()));
    }
    let what = format!("{} {}", kind.name(), interpreter.display());
    let output = run(command, &what).await?;
    let version = match kind {
        Kind::Uv => output
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .trim_start_matches('v')
            .to_owned(),
        Kind::Node | Kind::Python => output.trim().trim_start_matches('v').to_owned(),
    };
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) if accepts(major, minor) => {}
        _ => {
            return Err(format!(
                "{what} is {version}, {minimum} or later is required"
            ));
        }
    }
    if kind == Kind::Node && !npm_cli(interpreter).is_file() {
        return Err(format!(
            "{what} has no bundled npm at {}",
            npm_cli(interpreter).display()
        ));
    }
    if !kind.launches_runtime() {
        let uvx = uvx(interpreter);
        if !uvx.is_file() {
            return Err(format!("{what} has no uvx at {}", uvx.display()));
        }
    }
    Ok(version)
}

fn uvx(uv: &Path) -> PathBuf {
    uv.with_file_name(if cfg!(windows) { "uvx.exe" } else { "uvx" })
}

fn npm_cli(node: &Path) -> PathBuf {
    let node = node.canonicalize().unwrap_or_else(|_| node.to_owned());
    let directory = node.parent().unwrap_or(Path::new(""));
    if cfg!(windows) {
        directory.join("node_modules/npm/bin/npm-cli.js")
    } else {
        directory.join("../lib/node_modules/npm/bin/npm-cli.js")
    }
}

async fn npm_ci(plan: &Plan, packages: &Path) -> Result<(), String> {
    let partial = sibling(packages, ".partial");
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    std::fs::write(partial.join("package.json"), NODE_PACKAGE)
        .and_then(|()| std::fs::write(partial.join("package-lock.json"), NODE_LOCK))
        .map_err(|e| e.to_string())?;
    let cache = sibling(packages, NPM_CACHE);
    let installed = install_locked(plan, &partial, &cache).await;
    let _ = std::fs::remove_dir_all(&cache);
    if let Err(error) = installed {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("Node packages not installed: {error}"));
    }
    std::fs::rename(&partial, packages).map_err(|e| e.to_string())
}

async fn install_locked(plan: &Plan, dir: &Path, cache: &Path) -> Result<(), String> {
    let mut errors = Vec::new();
    for registry in &plan.indexes {
        let mut command = tokio::process::Command::new(&plan.interpreter);
        command
            .arg(npm_cli(&plan.interpreter))
            .args([
                "ci",
                "--ignore-scripts",
                "--omit=dev",
                "--no-audit",
                "--no-fund",
                "--workspaces=false",
                "--registry",
                registry,
            ])
            .env("npm_config_cache", cache)
            .current_dir(dir);
        match run(command, "npm ci").await {
            Ok(_) => return Ok(()),
            Err(error) => errors.push(format!("{registry}: {error}")),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

async fn pip_install(plan: &Plan, packages: &Path) -> Result<(), String> {
    let partial = sibling(packages, ".partial");
    let requirements = sibling(packages, ".requirements.txt");
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::write(&requirements, PYTHON_REQUIREMENTS).map_err(|e| e.to_string())?;
    let mut errors = Vec::new();
    for index in &plan.indexes {
        let mut command = tokio::process::Command::new(&plan.interpreter);
        command
            .args([
                "-I",
                "-m",
                "pip",
                "install",
                "--require-hashes",
                "--no-deps",
                "--only-binary",
                ":all:",
                "--no-input",
                "--no-cache-dir",
                "--disable-pip-version-check",
                "--index-url",
                index,
                "--target",
            ])
            .arg(&partial)
            .arg("-r")
            .arg(&requirements)
            .env(
                "PIP_CONFIG_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            );
        match run(command, "pip install").await {
            Ok(_) => {
                errors.clear();
                break;
            }
            Err(error) => {
                let _ = std::fs::remove_dir_all(&partial);
                errors.push(format!("{index}: {error}"));
            }
        }
    }
    let _ = std::fs::remove_file(&requirements);
    if !errors.is_empty() {
        return Err(format!(
            "Python packages not installed: {}",
            errors.join("; ")
        ));
    }
    std::fs::rename(&partial, packages).map_err(|e| e.to_string())
}

pub struct ToolchainSourcePlugin {
    service: Key<RuntimeService>,
}
impl ToolchainSourcePlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            service: names.key()?,
        })
    }
}
impl DynPlugin for ToolchainSourcePlugin {
    fn name(&self) -> &str {
        "ToolchainSource"
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let port = ctx.clone();
            let service = self.service.clone();
            let host = Toolchains::new(Arc::new(move || {
                port.get_at(&service)
                    .map(|service| service.toolchains())
                    .unwrap_or_default()
            }));
            dim_agent_capabilities::host_platform::toolchain::provide(ctx, &host)?;
            Ok(Effect::Done)
        })
    }
}

pub struct RuntimeManagerPlugin {
    methods: Key<ManagementMethods>,
    service: Key<RuntimeService>,
    runtimes: Arc<Runtimes>,
    local: [Option<ForeignRuntime>; 3],
}
impl RuntimeManagerPlugin {
    pub(crate) fn new(
        names: &Names<'_>,
        runtimes: Arc<Runtimes>,
        node: ForeignRuntime,
        python: ForeignRuntime,
    ) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            service: names.key()?,
            runtimes,
            local: Kind::ALL.map(|kind| launch_command(kind, &node, &python)),
        })
    }
}
impl DynPlugin for RuntimeManagerPlugin {
    fn name(&self) -> &str {
        "RuntimeManager"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let records = read_records(&self.runtimes.record_file());
            let service = Arc::new(RuntimeService {
                runtimes: Mutex::new(self.runtimes.clone()),
                plans: Mutex::new(Kind::ALL.map(|kind| self.runtimes.plan(kind).clone())),
                config: Mutex::new(()),
                local: Mutex::new(self.local.clone()),
                states: Mutex::new(Kind::ALL.map(|_| State::Off)),
                pending_persist_auto: Mutex::new([false; 3]),
                persist_errors: Mutex::new([None, None, None]),
                versions: Mutex::new(Kind::ALL.map(|_| None)),
                record: tokio::sync::Mutex::new(()),
                ctx: ctx.clone(),
                stop: CancellationToken::new(),
                tasks: Mutex::new(Vec::new()),
                changes: broadcast::channel(64).0,
                watchers: Mutex::new(HashMap::new()),
            });
            let owned = service.clone();
            ctx.effect(move || async move {
                owned.stop.cancel();
                let tasks = std::mem::take(&mut *owned.tasks.lock().unwrap());
                for task in tasks {
                    let _ = task.await;
                }
                Ok(())
            })?;
            ctx.provide_at(self.service.clone(), service.clone())?;
            let handler = service.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "runtime",
                vec![
                    MethodDecl::new("runtime.list", false, Interruption::Report),
                    MethodDecl::new("runtime.install", true, Interruption::Report),
                    MethodDecl::new("runtime.configure", true, Interruption::Report),
                    MethodDecl {
                        progress: true,
                        ..MethodDecl::new("runtime.watch", false, Interruption::Report)
                    },
                ],
                Arc::new(move |call, stopping, progress| {
                    let MethodCall {
                        method,
                        params: value,
                        origin,
                    } = call;
                    let service = handler.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "runtime.list" => reply(service.list()),
                            "runtime.watch" => {
                                let Some(caller) = origin.caller else {
                                    return reply(Value::Object(Map::new()));
                                };
                                let mut changes = service.changes.subscribe();
                                let watch = service.register(caller.id());
                                let mut watching = Map::new();
                                watching.insert("kind".into(), Value::from("watching"));
                                progress.send(watch_item(0, watching));
                                let closed = caller.closed();
                                tokio::pin!(closed);
                                let mut seq = 1u64;
                                loop {
                                    tokio::select! {
                                        biased;
                                        _ = watch.takeover.cancelled() => break,
                                        _ = stopping.cancelled() => break,
                                        _ = &mut closed => break,
                                        change = changes.recv() => match change {
                                            Ok(name) => {
                                                progress.send(watch_item(seq, runtime_item(name)));
                                                seq += 1;
                                            }
                                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                                for kind in Kind::ALL {
                                                    let item = runtime_item(kind.name());
                                                    progress.send(watch_item(seq, item));
                                                    seq += 1;
                                                }
                                            }
                                            Err(broadcast::error::RecvError::Closed) => break,
                                        },
                                    }
                                }
                                service.forget(&watch);
                                reply(Value::Object(Map::new()))
                            }
                            "runtime.install" => {
                                #[derive(Deserialize)]
                                struct Install {
                                    name: String,
                                }
                                let Install { name } = params(value)?;
                                let kind = Kind::parse(&name).ok_or_else(|| {
                                    RpcError::invalid(format!("unknown runtime {name}"))
                                })?;
                                service.install_persisting_auto(kind).map_err(|error| {
                                    RpcError::app(-32000, "runtime_configuration", error)
                                })?;
                                reply(service.list().into_iter().find(|s| s.name == kind.name()))
                            }
                            "runtime.configure" => {
                                #[derive(Deserialize)]
                                struct Configure {
                                    name: String,
                                    #[serde(default)]
                                    source: Option<Source>,
                                    #[serde(default)]
                                    auto: Option<bool>,
                                }
                                let Configure { name, source, auto } = params(value)?;
                                let kind = Kind::parse(&name).ok_or_else(|| {
                                    RpcError::invalid(format!("unknown runtime {name}"))
                                })?;
                                service.configure(kind, source, auto).map_err(|error| {
                                    RpcError::app(-32000, "runtime_configuration", error)
                                })?;
                                reply(service.list().into_iter().find(|s| s.name == kind.name()))
                            }
                            _ => unreachable!("registered runtime management method"),
                        }
                    })
                }),
            )?;
            for kind in Kind::ALL {
                if (self.runtimes.plan(kind).auto || records.contains_key(kind.name()))
                    && let Err(error) = service.install(kind)
                {
                    tracing::warn!(runtime = kind.name(), %error, "runtime configuration did not read");
                }
            }
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Archive, Choices, Environment, Kind, PINS, Pins, Plan, Record, RuntimeService, Runtimes,
        Source, State, checksum, client, create_externally_managed, download, externally_managed,
        hex, installed_toolchain, launch, read_records, unpack,
    };
    use rutis::host::CtxHost;
    use sha2::{Digest, Sha256};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn every_release_platform_has_an_archive_and_an_official_checksum() {
        let pins: Pins = serde_json::from_str(PINS).unwrap();
        assert!(pins.node.checksums.starts_with("https://nodejs.org/"));
        assert!(
            pins.python
                .checksums
                .starts_with("https://github.com/astral-sh/python-build-standalone/")
        );
        assert!(
            pins.uv
                .checksums
                .starts_with("https://github.com/astral-sh/uv/releases/")
        );
        for platform in [
            "darwin-arm64",
            "darwin-x64",
            "linux-arm64",
            "linux-x64",
            "windows-arm64",
            "windows-x64",
        ] {
            for pin in [&pins.node, &pins.python, &pins.uv] {
                assert!(pin.files.contains_key(platform), "{platform}");
            }
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dim-rm-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn a_download_that_does_not_match_its_published_checksum_is_refused() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let published = "ab".repeat(32);
        let sums = format!(
            "{published}  node.tar.gz\n{}  other.tar.gz\n",
            "cd".repeat(32)
        );
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 1024];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let body = if String::from_utf8_lossy(&request[..read]).contains("SUMS") {
                    sums.clone()
                } else {
                    "tampered".to_owned()
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let client = client().unwrap();
        let archive = |file: &str| Archive {
            file: file.into(),
            checksums: format!("http://{address}/SUMS"),
        };
        assert_eq!(
            checksum(&client, &archive("node.tar.gz")).await.unwrap(),
            published
        );
        let unlisted = checksum(&client, &archive("node.zip")).await.unwrap_err();
        assert!(
            unlisted.contains("lists no SHA-256 for node.zip"),
            "{unlisted}"
        );
        let root = scratch("pin");
        let directory = root.join("node-v0-test");
        let error = download(
            &client,
            &[format!("http://{address}/{{file}}")],
            "node.tar.gz",
            &published,
            &directory,
            None,
        )
        .await
        .unwrap_err();
        assert!(error.contains("does not match the published"), "{error}");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn archive(path: &Path, build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) {
        let mut builder = tar::Builder::new(Vec::new());
        build(&mut builder);
        let tar = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tar).unwrap();
        std::fs::write(path, gz.finish().unwrap()).unwrap();
    }

    #[test]
    fn unpacking_stays_inside_its_directory() {
        let root = scratch("unpack");
        let entry = |builder: &mut tar::Builder<Vec<u8>>, kind, path: &str, link: Option<&str>| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_mode(0o755);
            header.set_size(if link.is_some() { 0 } else { 2 });
            if let Some(link) = link {
                header.set_link_name(link).unwrap();
            }
            let name = &mut header.as_gnu_mut().unwrap().name;
            name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            let data: &[u8] = if link.is_some() { b"" } else { b"ok" };
            builder.append(&header, data).unwrap();
        };
        let good = root.join("good.tar.gz");
        archive(&good, |b| {
            entry(b, tar::EntryType::Regular, "top/bin/node", None);
            entry(
                b,
                tar::EntryType::Symlink,
                "top/bin/npm",
                Some("../lib/npm.js"),
            );
        });
        unpack("good.tar.gz", &good, &root.join("good")).unwrap();
        assert_eq!(std::fs::read(root.join("good/bin/node")).unwrap(), b"ok");
        assert!(root.join("good/bin/npm").is_symlink());
        for (name, kind, path, link) in [
            ("parent", tar::EntryType::Regular, "top/../../escape", None),
            ("rooted", tar::EntryType::Regular, "/top/escape", None),
            (
                "link",
                tar::EntryType::Symlink,
                "top/bin/x",
                Some("../../../etc/passwd"),
            ),
            (
                "absolute",
                tar::EntryType::Symlink,
                "top/bin/y",
                Some("/etc/passwd"),
            ),
        ] {
            let file = root.join(format!("{name}.tar.gz"));
            archive(&file, |b| entry(b, kind, path, link));
            let error = unpack("x.tar.gz", &file, &root.join(name)).unwrap_err();
            assert!(error.contains("refusing"), "{name}: {error}");
        }
        assert!(!root.parent().unwrap().join("escape").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unpacking_drops_privileged_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("mode");
        let file = root.join("mode.tar.gz");
        archive(&file, |builder| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_path("top/bin/node").unwrap();
            header.set_mode(0o7777);
            header.set_size(2);
            header.set_cksum();
            builder.append(&header, &b"ok"[..]).unwrap();
        });
        unpack("mode.tar.gz", &file, &root.join("out")).unwrap();
        let mode = std::fs::metadata(root.join("out/bin/node"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o755);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unzipping_stays_inside_and_refuses_links() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let root = scratch("unzip");
        let build = |name: &str, add: &dyn Fn(&mut zip::ZipWriter<std::fs::File>)| {
            let path = root.join(name);
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            add(&mut writer);
            writer.finish().unwrap();
            path
        };
        let good = build("good.zip", &|w| {
            w.start_file(
                "top/node.exe",
                SimpleFileOptions::default().unix_permissions(0o4755),
            )
            .unwrap();
            w.write_all(b"ok").unwrap();
        });
        unpack("good.zip", &good, &root.join("good")).unwrap();
        assert_eq!(std::fs::read(root.join("good/node.exe")).unwrap(), b"ok");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join("good/node.exe"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o7000, 0);
        }
        type Add<'a> = &'a dyn Fn(&mut zip::ZipWriter<std::fs::File>);
        let cases: [(&str, Add); 3] = [
            ("parent", &|w| {
                w.start_file("top/../../escape", SimpleFileOptions::default())
                    .unwrap();
                w.write_all(b"x").unwrap();
            }),
            ("absolute", &|w| {
                w.start_file("/tmp/escape", SimpleFileOptions::default())
                    .unwrap();
                w.write_all(b"x").unwrap();
            }),
            ("link", &|w| {
                w.add_symlink("top/link", "../../../etc", SimpleFileOptions::default())
                    .unwrap();
            }),
        ];
        for (name, add) in cases {
            let file = build(&format!("{name}.zip"), add);
            let error = unpack("x.zip", &file, &root.join(name)).unwrap_err();
            assert!(error.contains("refusing"), "{name}: {error}");
        }
        assert!(!root.parent().unwrap().join("escape").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_zip_without_a_wrapper_keeps_its_entries_at_the_root() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let root = scratch("flat");
        let file = root.join("uv.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
        for name in ["uv.exe", "uvx.exe", "uvw.exe"] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"ok").unwrap();
        }
        writer.finish().unwrap();
        unpack("uv.zip", &file, &root.join("out")).unwrap();
        for name in ["uv.exe", "uvx.exe", "uvw.exe"] {
            assert_eq!(
                std::fs::read(root.join("out").join(name)).unwrap(),
                b"ok",
                "{name}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_acquired_python_carries_the_marker_before_its_directory_is_renamed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = scratch("marker-download");
        let source = root.join("python.tar.gz");
        archive(&source, |builder| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_path("python/lib/python3.12/os.py").unwrap();
            header.set_mode(0o644);
            header.set_size(2);
            header.set_cksum();
            builder.append(&header, &b"ok"[..]).unwrap();
        });
        let bytes = std::fs::read(&source).unwrap();
        let published = hex(&Sha256::digest(&bytes));
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request).await.unwrap_or(0);
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            bytes.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.write_all(&bytes).await;
            }
        });
        let directory = root.join("python-3.12-test");
        download(
            &client().unwrap(),
            &[format!("http://{address}/{{file}}")],
            "python.tar.gz",
            &published,
            &directory,
            Some(PathBuf::from("lib/python3.12/EXTERNALLY-MANAGED")),
        )
        .await
        .unwrap();
        let marker = directory.join("lib/python3.12/EXTERNALLY-MANAGED");
        let text = std::fs::read_to_string(&marker).unwrap();
        assert!(
            text.starts_with("[externally-managed]") && text.contains("Error="),
            "{text}"
        );
        assert!(!root.join("python-3.12-test.partial").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_installed_directory_gets_the_marker_only_when_it_is_missing() {
        let root = scratch("marker-start");
        let directory = root.join("python-3.12-test");
        let marker = directory.join("lib/python3.12/EXTERNALLY-MANAGED");
        create_externally_managed(&marker).unwrap();
        assert!(
            std::fs::read_to_string(&marker)
                .unwrap()
                .starts_with("[externally-managed]")
        );
        std::fs::write(&marker, "mine").unwrap();
        create_externally_managed(&marker).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "mine");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_marker_path_is_the_stdlib_directory_of_the_archive_layout() {
        let root = PathBuf::from("/scratch");
        let plan = Plan {
            source: Source::Download,
            auto: false,
            version: "3.12.15+20261003".into(),
            interpreter: root.join("python-3.12.15-test/bin/python3"),
            archive: Some((
                Archive {
                    file: "python.tar.gz".into(),
                    checksums: "https://example.invalid/SHA256SUMS".into(),
                },
                root.join("python-3.12.15-test"),
            )),
            fallback_download: None,
            sources: vec![],
            packages: Some(root.join("python-packages-test")),
            indexes: vec![],
        };
        assert_eq!(
            externally_managed(&plan),
            Some(root.join("python-3.12.15-test/lib/python3.12/EXTERNALLY-MANAGED"))
        );
    }

    #[test]
    fn only_a_downloaded_runtime_is_a_toolchain() {
        use dim_agent_capabilities::host_platform::toolchain::InstalledToolchain;
        let root = scratch("toolchain");
        let archive = root.join("python-3.12.15-test");
        std::fs::create_dir_all(archive.join("bin")).unwrap();
        let packages = root.join("python-packages-test");
        std::fs::create_dir_all(&packages).unwrap();
        let plan = Plan {
            source: Source::Download,
            auto: false,
            version: "3.12.15+20261003".into(),
            interpreter: archive.join("bin/python3"),
            archive: Some((
                Archive {
                    file: "python.tar.gz".into(),
                    checksums: "https://example.invalid/SHA256SUMS".into(),
                },
                archive.clone(),
            )),
            fallback_download: None,
            sources: vec![],
            packages: Some(packages),
            indexes: vec![],
        };
        let record = Record::of(&plan, &plan.version, None);
        assert_eq!(
            installed_toolchain(Kind::Python, &plan, Some(&record)),
            Some(InstalledToolchain {
                bin: archive.join("bin"),
                root: archive.clone(),
            })
        );
        assert_eq!(
            installed_toolchain(Kind::Python, &plan, None),
            None,
            "a runtime the record does not mark installed is not a toolchain"
        );
        let system = Plan {
            source: Source::System,
            archive: None,
            interpreter: root.join("no-system-python"),
            ..plan.clone()
        };
        let record = Record::of(&system, "3.12.9", None);
        assert_eq!(
            installed_toolchain(Kind::Python, &system, Some(&record)),
            None,
            "a system interpreter contributes nothing"
        );
        let tool = Plan {
            source: Source::Download,
            auto: false,
            version: "0.13.7".into(),
            interpreter: archive.join("uv"),
            packages: None,
            ..plan.clone()
        };
        let record = Record::of(&tool, &tool.version, None);
        assert_eq!(
            installed_toolchain(Kind::Uv, &tool, Some(&record)),
            None,
            "a tool whose executable is gone is not installed"
        );
        std::fs::write(&tool.interpreter, b"ok").unwrap();
        assert_eq!(
            installed_toolchain(Kind::Uv, &tool, Some(&record)),
            Some(InstalledToolchain {
                bin: archive.clone(),
                root: archive.clone(),
            })
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unset_source_falls_back_to_managed_download_when_system_runtime_is_incompatible() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("fallback-download");
        let home = root.join("home");
        let search = root.join("bin");
        std::fs::create_dir_all(&search).unwrap();

        let old_node = search.join("node");
        let node_checked = root.join("node-checked");
        std::fs::write(
            &old_node,
            format!(
                "#!/bin/sh\necho checked > {:?}\necho v16.18.0\n",
                node_checked
            ),
        )
        .unwrap();
        std::fs::set_permissions(&old_node, std::fs::Permissions::from_mode(0o755)).unwrap();

        let old_uv = search.join("uv");
        std::fs::write(&old_uv, "#!/bin/sh\necho 'uv 0.10.0'\n").unwrap();
        std::fs::set_permissions(&old_uv, std::fs::Permissions::from_mode(0o755)).unwrap();

        let node_tar = root.join("node.tar.gz");
        archive(&node_tar, |builder| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_path("node-v24/bin/node").unwrap();
            header.set_mode(0o755);
            let script = b"#!/bin/sh\necho v24.21.0\n";
            header.set_size(script.len() as u64);
            header.set_cksum();
            builder.append(&header, &script[..]).unwrap();
        });
        let node_bytes = std::fs::read(&node_tar).unwrap();
        let node_sha = hex(&Sha256::digest(&node_bytes));

        let uv_tar = root.join("uv.tar.gz");
        archive(&uv_tar, |builder| {
            for (entry_path, body) in [
                ("uv-0.13/uv", &b"#!/bin/sh\necho 'uv 0.13.7'\n"[..]),
                ("uv-0.13/uvx", &b"#!/bin/sh\nexit 0\n"[..]),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Regular);
                header.set_path(entry_path).unwrap();
                header.set_mode(0o755);
                header.set_size(body.len() as u64);
                header.set_cksum();
                builder.append(&header, body).unwrap();
            }
        });
        let uv_bytes = std::fs::read(&uv_tar).unwrap();
        let uv_sha = hex(&Sha256::digest(&uv_bytes));

        let sums = format!("{node_sha}  node.tar.gz\n{uv_sha}  uv.tar.gz\n");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut request = [0u8; 1024];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..read]);
                let body: &[u8] = if line.contains("GET /SHASUMS256.txt ") {
                    sums.as_bytes()
                } else if line.contains("GET /node.tar.gz ") {
                    &node_bytes
                } else if line.contains("GET /uv.tar.gz ") {
                    &uv_bytes
                } else {
                    b""
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.write_all(body).await;
            }
        });

        let env = Environment {
            path: search.into_os_string(),
            ..Default::default()
        };
        let runtimes = Arc::new(Runtimes::load(&home, &Choices::new(), Some(env.clone())).unwrap());
        assert!(!node_checked.exists(), "loading plans must not run node");
        assert_eq!(runtimes.plan(Kind::Node).source, Source::System);
        assert!(runtimes.plan(Kind::Node).fallback_download.is_some());
        assert_eq!(runtimes.plan(Kind::Uv).source, Source::System);
        assert!(runtimes.plan(Kind::Uv).fallback_download.is_some());

        let mut plans = Kind::ALL.map(|kind| runtimes.plan(kind).clone());
        for (kind, file) in [(Kind::Node, "node.tar.gz"), (Kind::Uv, "uv.tar.gz")] {
            let plan = &mut plans[kind as usize];
            let fallback = plan
                .fallback_download
                .as_mut()
                .expect("unset source keeps a download fallback");
            fallback.archive.0 = Archive {
                file: file.into(),
                checksums: format!("http://{address}/SHASUMS256.txt"),
            };
            plan.sources = vec![format!("http://{address}/{{file}}")];
        }
        std::fs::create_dir_all(
            plans[Kind::Node as usize]
                .packages
                .as_ref()
                .expect("node packages"),
        )
        .unwrap();

        let expected_node_interpreter = plans[Kind::Node as usize]
            .fallback_download
            .as_ref()
            .unwrap()
            .interpreter
            .clone();
        let expected_uv_interpreter = plans[Kind::Uv as usize]
            .fallback_download
            .as_ref()
            .unwrap()
            .interpreter
            .clone();

        let ctx = rutis::Ctx::root().unwrap();
        let local = Kind::ALL.map(|kind| launch(kind, &plans[kind as usize], &runtimes));
        let service = RuntimeService {
            runtimes: Mutex::new(runtimes.clone()),
            plans: Mutex::new(plans),
            config: Mutex::new(()),
            local: Mutex::new(local),
            states: Mutex::new(Kind::ALL.map(|_| State::Off)),
            pending_persist_auto: Mutex::new([false; 3]),
            persist_errors: Mutex::new([None, None, None]),
            versions: Mutex::new(Kind::ALL.map(|_| None)),
            record: tokio::sync::Mutex::new(()),
            ctx,
            stop: CancellationToken::new(),
            tasks: Mutex::new(Vec::new()),
            changes: broadcast::channel(16).0,
            watchers: Mutex::new(std::collections::HashMap::new()),
        };

        let node_version = service.acquire(Kind::Node).await.unwrap();
        assert!(node_checked.exists(), "system node was checked first");
        assert_eq!(node_version, runtimes.plan(Kind::Node).version);
        {
            let plan = &service.plans.lock().unwrap()[Kind::Node as usize];
            assert_eq!(plan.source, Source::Download);
            assert_eq!(plan.interpreter, expected_node_interpreter);
            assert!(plan.interpreter.is_file());
        }

        let uv_version = service.acquire(Kind::Uv).await.unwrap();
        assert_eq!(uv_version, runtimes.plan(Kind::Uv).version);
        service.states.lock().unwrap()[Kind::Uv as usize] = State::Installed;
        service.versions.lock().unwrap()[Kind::Uv as usize] = Some(uv_version);
        let listed = service.list();
        assert_eq!(listed[Kind::Uv as usize].source, Source::Download);
        assert_eq!(listed[Kind::Uv as usize].status, "ready");
        assert_eq!(
            listed[Kind::Uv as usize].path.as_deref(),
            expected_uv_interpreter.to_str()
        );

        assert!(
            !home.join("runtimes/config.json").exists(),
            "fallback must not rewrite user runtime preferences"
        );
        let records = read_records(&home.join("runtimes/runtimes.json"));
        assert_eq!(records["node"].source, Source::Download);
        assert_eq!(records["node"].sha256.as_deref(), Some(node_sha.as_str()));
        assert_eq!(records["uv"].source, Source::Download);
        assert_eq!(records["uv"].sha256.as_deref(), Some(uv_sha.as_str()));
        assert_eq!(
            service.toolchains().len(),
            2,
            "both fallback downloads register as managed toolchains"
        );

        let reloaded = Runtimes::load(&home, &Choices::new(), Some(env)).unwrap();
        assert_eq!(reloaded.plan(Kind::Node).source, Source::Download);
        assert!(reloaded.plan(Kind::Node).fallback_download.is_none());
        assert_eq!(reloaded.plan(Kind::Uv).source, Source::Download);
        assert!(reloaded.plan(Kind::Uv).fallback_download.is_none());

        server_task.abort();
        std::fs::remove_dir_all(root).unwrap();
    }
}
