pub(crate) mod configure;
pub(crate) mod mcp;

use crate::{
    Result,
    args::{Options, SERVER_REQUIREMENT},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub(crate) const STARTUP_RETRY: &str = "DIMCODE_STARTUP_RETRY";
pub(crate) const SERVER_BINARY_ENV: &str = "DIMCODE_SERVER_BINARY";

#[derive(Clone, Debug)]
pub(crate) struct NewerStore {
    pub(crate) diagnostic: String,
}

impl std::fmt::Display for NewerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.diagnostic)
    }
}

impl std::error::Error for NewerStore {}

pub use dim_client::{
    Client, ConnectionConfig, DaemonProfile, Message, RequestTooLarge, RpcError, Server, app_error,
};

pub(crate) const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(250);
pub(crate) const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(2);
const RECONNECT_BUDGET: Duration = Duration::from_secs(60);

pub(crate) fn reconnect_budget() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var_os("DIM_TEST_RECONNECT_TIMEOUT_MS")
        .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
    {
        return Duration::from_millis(millis);
    }
    RECONNECT_BUDGET
}

pub(crate) fn is_shutdown_rpc_error(error: &dim_client::RpcError) -> bool {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("appError"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|code| matches!(code, "daemon_draining" | "service_reloading"))
        || (error.code == -32603 && error.message == "Server is shutting down")
}

pub(crate) fn is_reconnectable_error(error: &crate::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some()
        || error
            .downcast_ref::<dim_client::RpcError>()
            .is_some_and(is_shutdown_rpc_error)
}

pub(crate) fn is_endpoint_unavailable(error: &crate::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|io| {
        matches!(
            io.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        )
    })
}

pub(crate) async fn reconnect_client(
    config: &ConnectionConfig,
    features: &[&str],
) -> Result<Client> {
    let mut config = config.clone();
    loop {
        let mut client = Client::open(&config, false).await?;
        let id = client.greet_with_features(features).await?;
        let greeting = match client
            .response(id)
            .await
            .and_then(|reply| client.complete_hello(reply))
        {
            Err(error) if hello_invalid_params(&error) => {
                let id = client.greet_without_features().await?;
                client
                    .response(id)
                    .await
                    .and_then(|reply| client.complete_hello(reply))
            }
            other => other,
        };
        match greeting {
            Ok(_) => return Ok(client),
            Err(error)
                if protocol_refused(&error) && config.protocol_version > CLIENT_PROTOCOL_FLOOR =>
            {
                config.protocol_version -= 1;
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn server(options: &Options) -> Result<Server> {
    let Some(path) = &options.server else {
        return Ok(Server {
            program: crate::commands::update::launch_exe()?,
            embedded: true,
        });
    };
    if is_this_executable(path) {
        return Err(format!(
            "{SERVER_REQUIREMENT}, not this executable ({}); without --server, this \
             executable's app-server subcommand runs",
            path.display()
        )
        .into());
    }
    Ok(Server {
        program: path.clone(),
        embedded: false,
    })
}

fn is_this_executable(path: &Path) -> bool {
    crate::commands::update::launch_exe().is_ok_and(|executable| same_file(path, &executable))
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(a), Ok(b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
            return false;
        };
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        let (Ok(a), Ok(b)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) else {
            return false;
        };
        a == b
    }
}

pub fn web_assets(executable: &Path, home: &Path) -> Option<PathBuf> {
    web_assets_in(std::env::var_os("DIMCODE_WEB_ASSETS"), executable, home)
}

fn web_assets_in(configured: Option<OsString>, executable: &Path, home: &Path) -> Option<PathBuf> {
    let candidates = [
        configured.map(PathBuf::from),
        executable
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("web")),
        Some(home.join("web")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|directory| directory.join("index.html").is_file())
}

fn default_plugins(executable: &Path) -> Option<PathBuf> {
    [
        std::env::var_os("DIMCODE_DEFAULT_PLUGINS").map(PathBuf::from),
        executable
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("default-plugins.json")),
    ]
    .into_iter()
    .flatten()
    .find(|file| file.is_file())
}

pub fn web_hint(error: &crate::Error, executable: &Path, home: &Path) -> Option<(String, String)> {
    let install = if dim_agent_capabilities::build::release() {
        "Install it with `dimcode web install`".to_owned()
    } else {
        "Set DIMCODE_WEB_ASSETS to a frontend built from this source, or build the App Server with the embedded-web feature".to_owned()
    };
    match app_error(error)? {
        "web_assets_missing" if web_assets(executable, home).is_some() => Some((
            "The Web workspace was installed after the daemon started".into(),
            "Restart the daemon with `dimcode daemon stop`, then try again".into(),
        )),
        "web_assets_missing" => Some(("The Web workspace is not installed".into(), install)),
        "web_assets_incompatible" => Some((
            format!(
                "The installed Web workspace does not fit dimcode {}",
                dim_agent_capabilities::build::current()
            ),
            install,
        )),
        _ => None,
    }
}

pub fn resume_failure(context: &str, error: crate::Error) -> crate::Error {
    match app_error(&error) {
        Some("session_protocol_version") => error,
        _ => format!("{context}: {error}").into(),
    }
}

pub fn resume_can_succeed(error: &crate::Error) -> bool {
    app_error(error) != Some("session_protocol_version")
}

pub fn startup_failure_text(error: &crate::Error) -> String {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error.as_ref());
    while let Some(current) = cause {
        if let Some(io) = current.downcast_ref::<std::io::Error>()
            && let Some((what, advice)) = socket_failure(io)
        {
            return format!("Cannot reach the App Server: {what}. {advice} ({io})");
        }
        cause = current.source();
    }
    error.to_string()
}

fn socket_failure(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    let retry = "Run the command again.";
    let check_network = "Check the network adapter or VPN state and run the command again.";
    match error.raw_os_error()? {
        10055 => Some((
            "the Windows network stack could not allocate a socket buffer (WSAENOBUFS)",
            check_network,
        )),
        10053 | 10054 => Some((
            "the connection to the local server was reset (WSAECONNABORTED/WSAECONNRESET)",
            retry,
        )),
        10060 => Some((
            "the connection to the local server timed out (WSAETIMEDOUT)",
            retry,
        )),
        10061 => Some(("nothing accepted the connection (WSAECONNREFUSED)", retry)),
        10050 | 10051 | 10065 => Some((
            "the network is down or unreachable (WSAENETDOWN/WSAENETUNREACH/WSAEHOSTUNREACH)",
            check_network,
        )),
        _ => None,
    }
}

pub const SERVER_NAME: &str = if cfg!(windows) {
    "dimcode-server.exe"
} else {
    "dimcode-server"
};

const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(10);
const DAEMON_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
const START_LOCK_TIMEOUT: Duration =
    Duration::from_secs(DAEMON_SHUTDOWN_TIMEOUT.as_secs() + DAEMON_START_TIMEOUT.as_secs() + 10);
const STARTUP_POLL: Duration = Duration::from_millis(50);
const CLIENT_PROTOCOL_FLOOR: u32 = 3;

pub(crate) fn startup_note_for(database: &Path) -> std::path::PathBuf {
    let resolved = database.canonicalize();
    let database = resolved.as_deref().unwrap_or(database);
    let mut note = database.as_os_str().to_os_string();
    note.push(".startup");
    std::path::PathBuf::from(note)
}

fn daemon_start_timeout() -> Duration {
    test_timeout("DIM_TEST_DAEMON_START_TIMEOUT_MS").unwrap_or(DAEMON_START_TIMEOUT)
}

fn daemon_shutdown_timeout() -> Duration {
    test_timeout("DIM_TEST_DAEMON_SHUTDOWN_TIMEOUT_MS").unwrap_or(DAEMON_SHUTDOWN_TIMEOUT)
}

fn start_lock_timeout() -> Duration {
    test_timeout("DIM_TEST_START_LOCK_TIMEOUT_MS").unwrap_or(START_LOCK_TIMEOUT)
}

fn test_timeout(name: &str) -> Option<Duration> {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Some(Duration::from_millis(millis));
    }
    #[cfg(not(debug_assertions))]
    let _ = name;
    None
}

fn open_start_lock(native_home: &Path) -> io::Result<std::fs::File> {
    let path = native_home.join("daemon.start.lock");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Daemon start lock must be a private file owned by the current user",
            ));
        }
    }
    Ok(file)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreUpgrade {
    pub from: u32,
    pub to: u32,
    pub stage: Option<UpgradeStage>,
    pub elapsed: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeStage {
    Images,
    Index,
    Verify,
}
impl UpgradeStage {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "images" => Some(Self::Images),
            "index" => Some(Self::Index),
            "verify" => Some(Self::Verify),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Index => "index",
            Self::Verify => "verify",
        }
    }
}

struct ProgressNote {
    pid: u32,
    counter: u64,
    kind: ProgressKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProgressKind {
    StoreUpgrade {
        from: u32,
        to: u32,
        stage: Option<UpgradeStage>,
    },
    Assembly,
}
impl ProgressKind {
    fn same_series(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

fn read_note(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 16 * 1024 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

fn read_progress_note(path: &Path) -> Option<ProgressNote> {
    let text = read_note(path)?;
    let (header, body) = text.split_once('\n')?;
    let pid = header
        .strip_prefix("dimcode-startup-progress v1 pid=")?
        .parse()
        .ok()?;
    let mut fields = body.lines().next()?.split_whitespace();
    let kind = fields.next()?;
    let (mut from, mut to, mut counter, mut stage) = (None, None, None, None);
    for field in fields {
        let (name, value) = field.split_once('=')?;
        match name {
            "from" => from = Some(u32::try_from(value.parse::<u64>().ok()?).ok()?),
            "to" => to = Some(u32::try_from(value.parse::<u64>().ok()?).ok()?),
            "progress" => counter = Some(value.parse().ok()?),
            "stage" => stage = UpgradeStage::parse(value),
            _ => {}
        }
    }
    let kind = match kind {
        "store-upgrade" => ProgressKind::StoreUpgrade {
            from: from?,
            to: to?,
            stage,
        },
        "assembly" => ProgressKind::Assembly,
        _ => return None,
    };
    Some(ProgressNote {
        pid,
        counter: counter?,
        kind,
    })
}

#[derive(Default)]
struct ProgressWatch {
    pid: Option<u32>,
    kind: Option<ProgressKind>,
    counter: u64,
    reported: bool,
    started: Option<std::time::Instant>,
    line: crate::UpgradeLine,
}

enum ProgressReport {
    StoreUpgrade(StoreUpgrade),
    Assembly,
}

impl ProgressWatch {
    fn observe(
        &mut self,
        path: &Path,
        pid: Option<u32>,
        deadline: &mut tokio::time::Instant,
        timeout: Duration,
    ) -> Option<ProgressReport> {
        let note = read_progress_note(path)?;
        if pid.is_some_and(|pid| note.pid != pid) {
            return None;
        }
        if self.pid != Some(note.pid) {
            self.pid = Some(note.pid);
            self.counter = 0;
            self.started = None;
            self.line = crate::UpgradeLine::default();
        } else if self.kind.is_some_and(|kind| !kind.same_series(note.kind)) {
            self.counter = 0;
            self.started = None;
        }
        self.kind = Some(note.kind);
        if note.counter <= self.counter {
            return None;
        }
        self.counter = note.counter;
        let started = *self.started.get_or_insert_with(std::time::Instant::now);
        *deadline = tokio::time::Instant::now() + timeout;
        Some(match note.kind {
            ProgressKind::StoreUpgrade { from, to, stage } => {
                ProgressReport::StoreUpgrade(StoreUpgrade {
                    from,
                    to,
                    stage,
                    elapsed: started.elapsed(),
                })
            }
            ProgressKind::Assembly => ProgressReport::Assembly,
        })
    }
    fn reset(&mut self) {
        self.pid = None;
        self.kind = None;
        self.counter = 0;
        self.started = None;
        self.line = crate::UpgradeLine::default();
    }
    fn announce(&mut self, locale: crate::locale::Locale, upgrade: StoreUpgrade) {
        let text = match (self.reported, upgrade.stage) {
            (false, _) => crate::store_upgrade_line(locale, &upgrade),
            (true, Some(stage)) => {
                crate::store_upgrade_progress_line(locale, stage, upgrade.elapsed)
            }
            (true, None) => return,
        };
        self.reported = true;
        self.line.write(&text);
    }
    fn finish(&mut self) {
        self.line.finish();
    }
}

impl Drop for StartupWait<'_> {
    fn drop(&mut self) {
        self.watch.finish();
    }
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        unsafe { CloseHandle(handle) };
        true
    }
}

fn another_daemon_starting(note: &Path) -> Option<u32> {
    let note = read_progress_note(note)?;
    (note.pid != std::process::id()).then_some(note.pid)
}

pub(crate) struct StartupWait<'a> {
    note: &'a Path,
    watch: ProgressWatch,
    timeout: Duration,
    deadline: tokio::time::Instant,
    locale: crate::locale::Locale,
}

impl<'a> StartupWait<'a> {
    pub(crate) fn new(note: &'a Path, timeout: Duration, locale: crate::locale::Locale) -> Self {
        Self {
            note,
            watch: ProgressWatch::default(),
            timeout,
            deadline: tokio::time::Instant::now() + timeout,
            locale,
        }
    }

    pub(crate) fn observe(&mut self, pid: Option<u32>) {
        match self
            .watch
            .observe(self.note, pid, &mut self.deadline, self.timeout)
        {
            Some(ProgressReport::StoreUpgrade(upgrade)) => {
                self.watch.announce(self.locale, upgrade);
            }
            Some(ProgressReport::Assembly) | None => {}
        }
    }

    fn rebind(&mut self, timeout: Duration) {
        self.timeout = timeout;
        self.deadline = tokio::time::Instant::now() + timeout;
        self.watch.finish();
        self.watch.reset();
    }

    fn expired(&self) -> bool {
        tokio::time::Instant::now() >= self.deadline
    }

    fn observed_pid(&self) -> Option<u32> {
        self.watch.pid
    }

    fn observed_kind(&self) -> Option<ProgressKind> {
        self.watch.kind
    }
    async fn reply(&mut self, client: &mut Client, id: u64) -> Result<Value> {
        let reply = client.response(id);
        tokio::pin!(reply);
        loop {
            tokio::select! {
                biased;
                reply = &mut reply => return reply,
                () = tokio::time::sleep(STARTUP_POLL) => {}
            }
            self.observe(None);
            if self.expired() {
                return Err(
                    "App Server did not answer hello during startup; see daemon.log".into(),
                );
            }
        }
    }
}

async fn start_lock(native_home: &Path, wait: &mut StartupWait<'_>) -> Result<std::fs::File> {
    let file = open_start_lock(native_home)?;
    wait.rebind(start_lock_timeout());
    loop {
        match file.try_lock() {
            Ok(()) => {
                wait.rebind(daemon_start_timeout());
                return Ok(file);
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        wait.observe(None);
        if wait.expired() {
            return Err(format!(
                "Another client is starting or replacing the App Server and has not finished; see {}",
                native_home.join("daemon.log").display()
            )
            .into());
        }
        tokio::time::sleep(STARTUP_POLL).await;
    }
}

fn server_link(native_home: &Path, exe: &Path) -> PathBuf {
    let link = native_home.join(SERVER_NAME);
    let reuse = if cfg!(target_os = "macos") {
        std::fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink())
            && same_file(&link, exe)
    } else {
        same_file(&link, exe)
    };
    if reuse {
        return link;
    }
    let _ = std::fs::remove_file(&link);
    #[cfg(not(target_os = "macos"))]
    if std::fs::hard_link(exe, &link).is_ok() {
        return link;
    }
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(exe, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(exe, &link);
    match made {
        Ok(()) => link,
        Err(_) => exe.to_path_buf(),
    }
}

pub async fn stop(client: Option<Client>) -> Result<i32> {
    let Some(client) = client else {
        println!("Daemon is not running.");
        return Ok(0);
    };
    shutdown(client).await?;
    println!("Daemon stopped.");
    Ok(0)
}

pub async fn shutdown(mut client: Client) -> Result<()> {
    if !client.offers("daemon.shutdown.completed") {
        return Err("Daemon does not support verified shutdown completion; stop the older daemon with its matching CLI before restarting".into());
    }
    tokio::time::timeout(daemon_shutdown_timeout(), async {
        client.rpc("daemon.shutdown", json!({})).await?;
        client.wait_closed().await?;
        Ok::<_, crate::Error>(())
    })
    .await
    .map_err(|_| "Daemon shutdown timed out; it is still settling and was not force-killed")??;
    Ok(())
}

pub struct Link {
    pub client: Client,
    pub notice: Option<DaemonNotice>,
}

pub enum DaemonNotice {
    Kept {
        server: String,
        counts: Option<BusyCounts>,
    },
    Build {
        server: String,
        kind: BuildKind,
        command: String,
    },
}

#[derive(Clone, Copy)]
pub enum BuildKind {
    Different,
    Unverified,
}

#[derive(Clone, Copy, Default)]
pub struct BusyCounts {
    pub connections: u64,
    pub attached_sessions: u64,
    pub running: u64,
}

enum IdleShutdown {
    Stopped,
    Busy(Option<BusyCounts>),
}

fn busy_counts(error: &crate::Error) -> Option<BusyCounts> {
    let error = error.downcast_ref::<RpcError>()?;
    let data = error.data.as_ref()?;
    let count = |name: &str| data.get(name).and_then(serde_json::Value::as_u64);
    Some(BusyCounts {
        connections: count("connections")?,
        attached_sessions: count("attachedSessions")?,
        running: count("running")?,
    })
}

async fn shutdown_if_idle(client: &mut Client, accepted: &mut bool) -> Result<IdleShutdown> {
    tokio::time::timeout(daemon_shutdown_timeout(), async {
        match client.rpc("daemon.shutdown", json!({"ifIdle": true})).await {
            Ok(_) => {
                *accepted = true;
                client.wait_closed().await?;
                Ok(IdleShutdown::Stopped)
            }
            Err(error) if app_error(&error) == Some("daemon_busy") => {
                Ok(IdleShutdown::Busy(busy_counts(&error)))
            }
            Err(error) => Err(error),
        }
    })
    .await
    .map_err(|_| "Daemon shutdown timed out; it is still settling and was not force-killed")?
}

pub enum StopOutcome {
    NoDaemon,
    AlreadyCurrent,
    Stopped,
    Cancelled {
        needs_daemon: bool,
    },
    Failed {
        error: crate::Error,
        needs_daemon: bool,
    },
}

#[derive(Default)]
struct DrainProgress {
    accepted: bool,
}

async fn shutdown_draining(
    client: &mut Client,
    drain_timeout: Duration,
    progress: &mut DrainProgress,
) -> Result<()> {
    let timeout_ms = u64::try_from(drain_timeout.as_millis()).unwrap_or(u64::MAX);
    tokio::time::timeout(
        drain_timeout.saturating_add(daemon_shutdown_timeout()),
        async {
            client
                .rpc(
                    "daemon.shutdown",
                    json!({"drain": true, "drainTimeoutMs": timeout_ms}),
                )
                .await?;
            progress.accepted = true;
            client.wait_closed().await?;
            Ok::<_, crate::Error>(())
        },
    )
    .await
    .map_err(|_| "Daemon shutdown timed out; it is still settling and was not force-killed")?
}

async fn daemon_alive_after_drain(options: &Options, locale: crate::locale::Locale) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        match connect_inner(options, false, locale).await {
            Ok(Some(_)) => return true,
            Ok(None) => return false,
            Err(error) if app_error(&error) == Some("daemon_draining") => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(_) => return false,
        }
    }
}

pub(crate) struct Signals {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Signals {
    pub(crate) fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    pub(crate) async fn received(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub async fn stop_for_update(
    options: &Options,
    locale: crate::locale::Locale,
    drain_timeout: Duration,
    target_version: Option<&str>,
    signals: &mut Signals,
) -> StopOutcome {
    let command = invocation(options);
    let mut stop_options = options.clone();
    stop_options.action = crate::args::Action::DaemonStop;
    let linked = tokio::select! {
        biased;
        () = signals.received() => return StopOutcome::Cancelled { needs_daemon: false },
        linked = connect_inner(&stop_options, false, locale) => match linked {
            Ok(linked) => linked,
            Err(error) => {
                return StopOutcome::Failed {
                    error,
                    needs_daemon: false,
                };
            }
        },
    };
    let Some(Link { mut client, .. }) = linked else {
        return StopOutcome::NoDaemon;
    };
    if let Some(target) = target_version {
        let daemon_version = client.server_version();
        if daemon_version == target || crate::commands::update::newer(target, daemon_version) {
            return StopOutcome::AlreadyCurrent;
        }
    }
    if client.offers("daemon.shutdown.drain") {
        enum DrainWait {
            Stopped,
            Cancelled,
            Failed(crate::Error),
        }
        let mut stderr = std::io::stderr();
        let interactive = stderr.is_terminal() && !drain_timeout.is_zero();
        let mut progress = DrainProgress::default();
        let wait = {
            let draining = shutdown_draining(&mut client, drain_timeout, &mut progress);
            tokio::pin!(draining);
            let started = tokio::time::Instant::now();
            let mut interval = tokio::time::interval(Duration::from_millis(120));
            let mut drew = false;
            let wait = loop {
                tokio::select! {
                    biased;
                    () = signals.received() => break DrainWait::Cancelled,
                    result = &mut draining => break match result {
                        Ok(()) => DrainWait::Stopped,
                        Err(error) => DrainWait::Failed(error),
                    },
                    _ = interval.tick(), if interactive => {
                        let elapsed = started.elapsed();
                        if elapsed < Duration::from_millis(250) {
                            continue;
                        }
                        let frame = ['|', '/', '-', '\\'][(elapsed.as_millis() / 120 % 4) as usize];
                        let text = format!(
                            "{frame} Draining active work ({}s / {}s)",
                            elapsed.as_secs(),
                            drain_timeout.as_secs()
                        );
                        if crossterm::execute!(
                            stderr,
                            crossterm::cursor::MoveToColumn(0),
                            crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
                            crossterm::style::Print(text),
                        ).is_ok() {
                            drew = true;
                        }
                    }
                }
            };
            if drew {
                let _ = crossterm::execute!(
                    stderr,
                    crossterm::cursor::MoveToColumn(0),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
                );
            }
            wait
        };
        drop(client);
        return match wait {
            DrainWait::Stopped => StopOutcome::Stopped,
            DrainWait::Cancelled => StopOutcome::Cancelled {
                needs_daemon: progress.accepted
                    || !daemon_alive_after_drain(&stop_options, locale).await,
            },
            DrainWait::Failed(error) => StopOutcome::Failed {
                error,
                needs_daemon: progress.accepted
                    || !daemon_alive_after_drain(&stop_options, locale).await,
            },
        };
    }
    if !client.offers("daemon.shutdown.ifIdle") {
        return StopOutcome::Failed {
            error: format!(
                "The running server is too old to stop safely.\nClose all DimCode windows, run `{command} daemon stop`, then run: {command} update"
            )
            .into(),
            needs_daemon: false,
        };
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let mut accepted = false;
        let step = tokio::select! {
            biased;
            () = signals.received() => Some(Err(None)),
            step = shutdown_if_idle(&mut client, &mut accepted) => Some(step.map_err(Some)),
        };
        match step.expect("select yields a branch") {
            Ok(IdleShutdown::Stopped) => return StopOutcome::Stopped,
            Ok(IdleShutdown::Busy(_)) if tokio::time::Instant::now() < deadline => {
                tokio::select! {
                    biased;
                    () = signals.received() => {
                        return StopOutcome::Cancelled { needs_daemon: false };
                    }
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            Ok(IdleShutdown::Busy(counts)) => {
                let detail = counts.map_or_else(String::new, |counts| {
                    format!(
                        " (clients: {}, attached sessions: {}, running turns: {})",
                        counts.connections, counts.attached_sessions, counts.running
                    )
                });
                return StopOutcome::Failed {
                    error: format!(
                        "Other DimCode windows or tasks are using the server{detail}.\nClose them or let them finish, then run: {command} update"
                    )
                    .into(),
                    needs_daemon: false,
                };
            }
            Err(None) => {
                drop(client);
                return StopOutcome::Cancelled {
                    needs_daemon: accepted,
                };
            }
            Err(Some(error)) => {
                drop(client);
                let needs_daemon =
                    accepted || !daemon_alive_after_drain(&stop_options, locale).await;
                return StopOutcome::Failed {
                    error,
                    needs_daemon,
                };
            }
        }
    }
}

pub async fn start_replacement_daemon(
    options: &Options,
    launcher: &std::path::Path,
) -> std::result::Result<(), String> {
    let mut command = tokio::process::Command::new(launcher);
    if options.home_explicit {
        command.arg("--home").arg(&options.home);
    }
    if let Some(path) = &options.server {
        command.arg("--server").arg(path);
    }
    if let Some(path) = &options.model_config {
        command.arg("--model-config").arg(path);
    }
    command
        .args(["daemon", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot spawn {}: {error}", launcher.display()))?;
    let deadline = tokio::time::Instant::now() + daemon_start_timeout();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("cannot watch the replacement server: {error}"))?
        {
            break status;
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("the replacement server did not start in time".to_owned());
        }
        tokio::time::sleep(STARTUP_POLL).await;
    };
    if status.success() {
        return Ok(());
    }
    let mut errors = Vec::new();
    if let Some(mut stderr) = child.stderr.take() {
        use tokio::io::AsyncReadExt;
        let _ = stderr.read_to_end(&mut errors).await;
    }
    let detail = String::from_utf8_lossy(&errors);
    let detail = detail.lines().rev().find(|line| !line.trim().is_empty());
    Err(match detail {
        Some(line) => format!(
            "the replacement server did not start: {}",
            crate::sanitize::safe_line(line.trim())
        ),
        None => format!("the replacement server exited without starting ({status})"),
    })
}

async fn daemon_in_use(client: &mut Client) -> bool {
    let Ok(summaries) = client.rpc("session.summaries", json!({})).await else {
        return true;
    };
    let Some(sessions) = summaries.as_array() else {
        return true;
    };
    sessions.iter().any(|session| {
        let attached = session
            .get("attachedClients")
            .and_then(serde_json::Value::as_u64);
        let running = session.get("running").and_then(serde_json::Value::as_bool);
        match (attached, running) {
            (Some(attached), Some(running)) => attached > 0 || running,
            _ => true,
        }
    })
}

async fn adopt(
    mut client: Client,
    start: bool,
    server: &Server,
    desired: u32,
    locale: crate::locale::Locale,
    home: &Path,
) -> Result<Option<Link>> {
    let version = client.server_version().to_owned();
    let protocol = client.connection_config().protocol_version;
    if !(start && server.embedded) {
        return Ok(Some(Link {
            client,
            notice: None,
        }));
    }
    if crate::commands::update::newer(env!("CARGO_PKG_VERSION"), &version) && protocol >= desired {
        return Ok(Some(Link {
            client,
            notice: None,
        }));
    }
    if version == env!("CARGO_PKG_VERSION") && protocol >= desired {
        let kind = match (dim_agent_capabilities::build::build_id(), client.build_id()) {
            (Some(ours), Some(daemon)) if ours == daemon => {
                return Ok(Some(Link {
                    client,
                    notice: None,
                }));
            }
            (Some(_), Some(_)) => BuildKind::Different,
            (Some(_), None) => BuildKind::Unverified,
            (None, _) => {
                return Ok(Some(Link {
                    client,
                    notice: None,
                }));
            }
        };
        return Ok(Some(Link {
            client,
            notice: Some(DaemonNotice::Build {
                server: version,
                kind,
                command: daemon_stop_command(&server.program, home),
            }),
        }));
    }
    let counts = if client.offers("daemon.shutdown.ifIdle") {
        let mut accepted = false;
        match shutdown_if_idle(&mut client, &mut accepted).await? {
            IdleShutdown::Busy(counts) => counts,
            IdleShutdown::Stopped => return Ok(None),
        }
    } else if client.offers("daemon.shutdown.completed") && daemon_in_use(&mut client).await {
        None
    } else {
        shutdown(client).await?;
        return Ok(None);
    };
    if protocol < desired {
        return Err(crate::daemon_too_old(locale, &version, counts, protocol).into());
    }
    Ok(Some(Link {
        client,
        notice: Some(DaemonNotice::Kept {
            server: version,
            counts,
        }),
    }))
}

pub fn invocation(options: &Options) -> String {
    let program = invocation_word(&crate::commands::update::entry_command());
    if options.home_explicit {
        format!(
            "{program} --home {}",
            shell_word(&options.home.display().to_string())
        )
    } else {
        program
    }
}

fn daemon_stop_command(executable: &Path, home: &Path) -> String {
    let program = shell_word(&crate::commands::update::entry(executable));
    let home = shell_word(&home.display().to_string());
    format!("{program} --home {home} daemon stop")
}

pub(crate) fn invocation_word(word: &str) -> String {
    let quoted = shell_word(word);
    if cfg!(windows) && quoted.starts_with('\'') {
        format!("& {quoted}")
    } else {
        quoted
    }
}

pub(crate) fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./-".contains(&byte))
    {
        word.to_owned()
    } else if cfg!(windows) {
        format!("'{}'", word.replace('\'', "''"))
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
async fn connect_negotiating(
    config: &ConnectionConfig,
    starting: bool,
    negotiate: bool,
    wait: &mut StartupWait<'_>,
) -> Result<Option<Client>> {
    connect_negotiating_with_features(config, starting, negotiate, false, wait, &[]).await
}

fn is_hello_shutdown_rpc_error(error: &crate::Error) -> bool {
    app_error(error) == Some("daemon_draining")
        || error
            .downcast_ref::<RpcError>()
            .is_some_and(|rpc| rpc.code == -32603 && rpc.message == "Server is shutting down")
}

fn is_transient_disconnect_error(error: &crate::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|io| {
        matches!(
            io.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
        )
    })
}

fn is_transient_closing_error(error: &crate::Error, saw_shutdown: bool) -> bool {
    is_hello_shutdown_rpc_error(error) || (saw_shutdown && is_transient_disconnect_error(error))
}

async fn connect_negotiating_with_features(
    config: &ConnectionConfig,
    starting: bool,
    negotiate: bool,
    wait_on_closing: bool,
    wait: &mut StartupWait<'_>,
    features: &[&str],
) -> Result<Option<Client>> {
    let mut config = config.clone();
    let mut closing_extended = false;
    let mut saw_shutdown = false;
    loop {
        let mut client = match Client::open(&config, starting).await {
            Ok(client) => client,
            Err(error)
                if missing(&error)
                    || starting && cfg!(unix) && error.kind() == io::ErrorKind::WouldBlock =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let greeting = match client.greet_with_features(features).await {
            Ok(id) => {
                let greeting = wait.reply(&mut client, id).await;
                match greeting.and_then(|reply| client.complete_hello(reply)) {
                    Err(error) if hello_invalid_params(&error) => {
                        match client.greet_without_features().await {
                            Ok(id) => wait
                                .reply(&mut client, id)
                                .await
                                .and_then(|reply| client.complete_hello(reply)),
                            Err(error) => Err(error),
                        }
                    }
                    other => other,
                }
            }
            Err(error) => Err(error),
        };
        match greeting {
            Ok(_) => return Ok(Some(client)),
            Err(error)
                if negotiate
                    && protocol_refused(&error)
                    && config.protocol_version > CLIENT_PROTOCOL_FLOOR =>
            {
                config.protocol_version -= 1;
            }
            Err(error) if wait_on_closing && is_transient_closing_error(&error, saw_shutdown) => {
                saw_shutdown = true;
                if !closing_extended && test_timeout("DIM_TEST_DAEMON_START_TIMEOUT_MS").is_none() {
                    wait.rebind(daemon_shutdown_timeout().saturating_add(DAEMON_START_TIMEOUT));
                    closing_extended = true;
                }
                if wait.expired() {
                    return Err(error);
                }
                tokio::time::sleep(STARTUP_POLL).await;
            }
            Err(error)
                if wait_on_closing
                    && cfg!(unix)
                    && is_transient_disconnect_error(&error)
                    && std::fs::symlink_metadata(&config.endpoint)
                        .is_err_and(|err| err.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
    }
}

fn protocol_refused(error: &crate::Error) -> bool {
    error
        .downcast_ref::<RpcError>()
        .is_some_and(|refusal| refusal.code == -32000)
        && app_error(error) == Some("protocol_version")
}

fn hello_invalid_params(error: &crate::Error) -> bool {
    error
        .downcast_ref::<RpcError>()
        .is_some_and(|refusal| refusal.code == -32602)
        && app_error(error) == Some("invalid_params")
}

fn connection_config(
    options: &Options,
    endpoint: PathBuf,
    server: Server,
    profile: Option<DaemonProfile>,
) -> ConnectionConfig {
    ConnectionConfig {
        endpoint,
        server,
        profile,
        client_kind: if matches!(options.action, crate::args::Action::Acp { .. }) {
            "other"
        } else {
            "cli"
        },
        client_name: if matches!(options.action, crate::args::Action::Acp { .. }) {
            "AcpGateway"
        } else {
            "dimcode"
        },
        protocol_version: if matches!(options.action, crate::args::Action::Acp { .. }) {
            3
        } else {
            4
        },
    }
}

pub async fn connect_inner(
    options: &Options,
    start: bool,
    locale: crate::locale::Locale,
) -> Result<Option<Link>> {
    connect_inner_with_features(options, start, locale, &[]).await
}

pub async fn connect_inner_with_features(
    options: &Options,
    start: bool,
    locale: crate::locale::Locale,
    features: &[&str],
) -> Result<Option<Link>> {
    if let Some(endpoint) = &options.endpoint {
        let config = connection_config(options, endpoint.clone(), server(options)?, None);
        let client = tokio::time::timeout(
            DAEMON_START_TIMEOUT,
            Client::connect_with_features(&config, features),
        )
        .await??;
        return Ok(Some(Link {
            client,
            notice: None,
        }));
    }
    let link = connect_local_with_features(options, start, locale, features).await?;
    if start
        && link.is_some()
        && !matches!(options.action, crate::args::Action::Acp { .. })
        && let Some(notice) = take_legacy_v2_notice(options)
    {
        eprintln!("{notice}");
    }
    Ok(link)
}

const MAIN_DISTRIBUTIONS: &[(&str, &str, &str, &str)] = &[
    ("global", ".dim", ".dim", "dimglobal.sqlite"),
    ("cn", ".dimcode", ".dimcode", "dimcode.sqlite"),
];

fn take_legacy_v2_notice(options: &Options) -> Option<String> {
    if crate::commands::update::channel(env!("CARGO_PKG_VERSION")) != "beta" {
        return None;
    }
    let marker = options.home.join("rust/legacy-v2-notified");
    if marker.exists() {
        return None;
    }
    let isolated = options.home_explicit || std::env::var_os("DIMCODE_HOME").is_some();
    let user_home = if isolated {
        None
    } else {
        Some(PathBuf::from(std::env::var_os(if cfg!(windows) {
            "USERPROFILE"
        } else {
            "HOME"
        })?))
    };
    let mut sources: Vec<_> = MAIN_DISTRIBUTIONS
        .iter()
        .filter_map(|&(_, directory, _, database)| {
            let source = match &user_home {
                Some(home) => home.join(directory).join("v2"),
                None => options.home.join("v2"),
            };
            source.join(database).is_file().then_some(source)
        })
        .collect();
    sources.dedup();
    if sources.is_empty() {
        return None;
    }
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    file.open(marker).ok()?;
    let listed = sources
        .iter()
        .map(|path| crate::sanitize::safe(&path.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(", ");
    let command = if isolated {
        format!(
            "dimcode --home {}",
            shell_word(&options.home.display().to_string())
        )
    } else {
        "dimcode".to_owned()
    };
    Some(format!(
        "Legacy v2 data detected at {listed}.\n  You can postpone importing it indefinitely. Your legacy data stays untouched until you import it.\n  Importing large histories can take a while. Close the legacy CLI and Desktop before running `{command} migration`.\n  Use `{command} migration list` to check progress or `{command} migration retry TASK` to resume an interrupted import."
    ))
}

pub(crate) async fn connect_local(
    options: &Options,
    start: bool,
    locale: crate::locale::Locale,
) -> Result<Option<Link>> {
    connect_local_with_features(options, start, locale, &[]).await
}

pub(crate) async fn connect_local_with_features(
    options: &Options,
    start: bool,
    locale: crate::locale::Locale,
    features: &[&str],
) -> Result<Option<Link>> {
    let profile = if !start {
        None
    } else {
        Some(match &options.model_config {
            Some(path) => DaemonProfile::Configured {
                model_config_sha256: format!("{:x}", Sha256::digest(std::fs::read(path)?)),
            },
            None => DaemonProfile::Product,
        })
    };
    let home = std::path::absolute(options.home.join("."))?;
    let native_home = home.join("rust");
    if start {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&native_home)?;
    }
    let native_home = match std::fs::canonicalize(native_home) {
        Ok(path) => path,
        Err(error) if !start && error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(&native_home)?;
        if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err("Rust home must be private (0700) and owned by the current user".into());
        }
    }
    let startup_note = startup_note_for(&native_home.join("dimcode.sqlite"));
    #[cfg(unix)]
    let endpoint = native_home.join("daemon.sock");
    #[cfg(windows)]
    let endpoint = {
        let key = format!(
            "{:x}",
            Sha256::digest(format!("dimcode:{}", native_home.display()))
        );
        std::path::PathBuf::from(format!(r"\\.\pipe\dim-rust-{}", &key[..32]))
    };
    let server = server(options)?;
    let binary = &server.program;
    let connection = connection_config(options, endpoint.clone(), server.clone(), profile);
    let desired = connection.protocol_version;
    let negotiate = match options.action {
        crate::args::Action::DaemonStop => true,
        _ => start && server.embedded,
    };
    let mut wait = StartupWait::new(&startup_note, daemon_start_timeout(), locale);
    let mut startup_lock = if start && server.embedded {
        Some(start_lock(&native_home, &mut wait).await?)
    } else {
        None
    };
    let found = connect_negotiating_with_features(
        &connection,
        false,
        negotiate,
        start,
        &mut wait,
        features,
    )
    .await?;
    if let Some(client) = found
        && let Some(link) = adopt(client, start, &server, desired, locale, &home).await?
    {
        return Ok(Some(link));
    }
    if !start {
        return Ok(None);
    }
    if !binary.is_file() {
        return Err(if server.embedded {
            format!(
                "App Server binary is missing at {}; supply --server PATH",
                binary.display()
            )
        } else {
            format!("{SERVER_REQUIREMENT}; {} is missing", binary.display())
        }
        .into());
    }
    let log_path = native_home.join("daemon.log");
    let mut log = std::fs::OpenOptions::new();
    log.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let log = log.open(&log_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = log.metadata()?;
        if !metadata.is_file()
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err("Daemon log must be a private file owned by the current user".into());
        }
    }
    let program = if server.embedded {
        server_link(&native_home, binary)
    } else {
        binary.clone()
    };
    let mut command = Command::new(&program);
    command.args(server.subcommand());
    if server.embedded {
        command.env(SERVER_BINARY_ENV, binary);
        command.args(["--offline-migration-from", "unconfirmed"]);
        let helper = binary.with_file_name(format!("dim-sharing{}", std::env::consts::EXE_SUFFIX));
        if helper.is_file() {
            command.arg("--sharing-helper").arg(helper);
        }
    }
    for name in [
        "DIM_MODEL",
        "DIM_EFFORT_LEVEL",
        "DIM_BASE_URL",
        "DIM_API_FORMAT",
        "DIM_API_KEY",
        "DIM_AUTH_TOKEN",
        "DIM_CUSTOM_HEADERS",
        "DIM_MAX_CONTEXT_TOKENS",
        "DIM_MAX_OUTPUT_TOKENS",
        "DIM_AUTO_COMPACT_WINDOW",
    ] {
        command.env_remove(name);
    }
    command
        .current_dir(options.launch_dir())
        .env_remove(STARTUP_RETRY)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    command
        .arg(if cfg!(windows) { "--pipe" } else { "--unix" })
        .arg(&endpoint)
        .args(["--no-ws", "--home"])
        .arg(&native_home);
    if let Some(path) = &options.model_config {
        command.arg("--model-config").arg(path);
    } else {
        let product_home = std::fs::canonicalize(&options.home)?;
        command.arg("--product-home").arg(&product_home);
    }
    if let Some(path) = web_assets(binary, &options.home) {
        command.arg("--web-assets").arg(path);
    }
    if let Some(path) = default_plugins(binary) {
        command.arg("--defaults").arg(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000 | 0x00000200);
    }
    let mut waiting = another_daemon_starting(&startup_note);
    wait.rebind(daemon_start_timeout());
    let mut child: Option<std::process::Child> = None;
    let mut poll = Duration::from_millis(5);
    loop {
        if let Some(client) = connect_negotiating_with_features(
            &connection,
            true,
            negotiate,
            false,
            &mut wait,
            features,
        )
        .await?
        {
            match adopt(client, start, &server, desired, locale, &home).await? {
                Some(link) => return Ok(Some(link)),
                None => {
                    if let Some(mut child) = child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    waiting = None;
                }
            }
        }
        if let Some(pid) = waiting {
            if pid_alive(pid) {
                wait.observe(None);
                if let Some(active) = wait.observed_pid().filter(|active| {
                    *active != pid && *active != std::process::id() && pid_alive(*active)
                }) {
                    waiting = Some(active);
                    tokio::time::sleep(STARTUP_POLL).await;
                    continue;
                }
                if !wait.expired() {
                    tokio::time::sleep(STARTUP_POLL).await;
                    continue;
                }
                let kind = wait.observed_kind().or_else(|| {
                    read_progress_note(&startup_note)
                        .filter(|note| note.pid == pid)
                        .map(|note| note.kind)
                });
                return Err(stalled_owner_error(pid, kind, &log_path).into());
            }
            waiting = another_daemon_starting(&startup_note).filter(|next| pid_alive(*next));
            if waiting.is_some() {
                wait.rebind(daemon_start_timeout());
                tokio::time::sleep(STARTUP_POLL).await;
                continue;
            }
        }
        if child.is_none() {
            if let Some(active) =
                another_daemon_starting(&startup_note).filter(|pid| pid_alive(*pid))
            {
                waiting = Some(active);
                wait.rebind(daemon_start_timeout());
                continue;
            }
            wait.rebind(daemon_start_timeout());
            child = Some(command.spawn()?);
            poll = Duration::from_millis(5);
            tokio::time::sleep(poll).await;
            continue;
        }
        let spawned = child.as_mut().expect("the loop spawned a child");
        if let Some(status) = spawned.try_wait()? {
            let cause = startup_failure(&startup_note, spawned.id());
            if let Some((diagnostic, StartupFailure::MigrationRequired(from))) = &cause
                && server.embedded
            {
                drop(startup_lock.take());
                confirm_offline_migration(options, &home, diagnostic)?;
                startup_lock = Some(start_lock(&native_home, &mut wait).await?);
                waiting = another_daemon_starting(&startup_note);
                command.args(["--offline-migration-from", &from.to_string()]);
                child = None;
                continue;
            }
            return Err(match cause {
                Some((cause, failure)) => {
                    let diagnostic = format!("{cause}\n  Details: {}", log_path.display());
                    match failure {
                        StartupFailure::Newer if server.embedded => {
                            Box::new(NewerStore { diagnostic })
                        }
                        _ => diagnostic.into(),
                    }
                }
                None if server.embedded => {
                    format!("App Server exited ({status}); see {}", log_path.display()).into()
                }
                None => format!(
                    "{SERVER_REQUIREMENT}; it exited before serving ({status}); see {}",
                    log_path.display()
                )
                .into(),
            });
        }
        wait.observe(Some(spawned.id()));
        if wait.expired() {
            return Err(if server.embedded {
                format!("App Server startup timed out; see {}", log_path.display())
            } else {
                format!(
                    "{SERVER_REQUIREMENT}; it did not start in time; see {}",
                    log_path.display()
                )
            }
            .into());
        }
        poll = (poll * 2).min(STARTUP_POLL);
        tokio::time::sleep(poll).await;
    }
}

fn confirm_offline_migration(options: &Options, home: &Path, diagnostic: &str) -> Result<()> {
    let program = shell_word(&crate::commands::update::entry_command());
    let home = shell_word(&home.display().to_string());
    let migrate = crate::sanitize::safe(&format!("{program} --home {home} daemon migrate"));
    if options.json
        || matches!(options.action, crate::args::Action::Acp { .. })
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !io::stderr().is_terminal()
    {
        return Err(
            format!("{diagnostic}\n  Before starting Dim again, run:\n    {migrate}").into(),
        );
    }
    let diagnostic = crate::sanitize::safe(diagnostic);
    eprintln!(
        "{diagnostic}\n  Press Ctrl+C to leave the store unchanged. To upgrade later, run:\n    {migrate}"
    );
    eprint!("Rewrite the store now? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(format!("Store was not rewritten. To upgrade later, run `{migrate}`.").into())
    }
}

fn stalled_owner_error(pid: u32, kind: Option<ProgressKind>, log_path: &Path) -> String {
    let status = match kind {
        Some(ProgressKind::StoreUpgrade {
            from,
            to,
            stage: Some(stage),
        }) => format!(
            "Another dimcode-server (pid {pid}) is still upgrading the local store from format v{from} to v{to} (last stage: {}) and stopped reporting progress.",
            stage.as_str()
        ),
        Some(ProgressKind::StoreUpgrade {
            from,
            to,
            stage: None,
        }) => format!(
            "Another dimcode-server (pid {pid}) is still upgrading the local store from format v{from} to v{to} and stopped reporting progress."
        ),
        Some(ProgressKind::Assembly) | None => format!(
            "Another dimcode-server (pid {pid}) is still starting and stopped reporting progress."
        ),
    };
    format!(
        "{status}\n  Wait for it to finish or inspect that process, then run the command again.\n  Details: {}",
        log_path.display()
    )
}

fn startup_failure_note_for(startup_note: &Path, pid: u32) -> std::path::PathBuf {
    let mut path = startup_note.as_os_str().to_os_string();
    path.push(format!(".failure.{pid}"));
    std::path::PathBuf::from(path)
}

enum StartupFailure {
    Newer,
    MigrationRequired(u32),
    Other,
}

fn startup_failure(startup_note: &Path, pid: u32) -> Option<(String, StartupFailure)> {
    let per_pid = startup_failure_note_for(startup_note, pid);
    let per_pid_found = parse_startup_failure(&per_pid, pid);
    let _ = std::fs::remove_file(&per_pid);
    if per_pid_found.is_some() {
        return per_pid_found;
    }
    parse_startup_failure(startup_note, pid)
}

fn parse_startup_failure(path: &Path, pid: u32) -> Option<(String, StartupFailure)> {
    let text = read_note(path)?;
    let (header, body) = text.split_once('\n')?;
    if header != format!("dimcode-startup-failure v1 pid={pid}") {
        return None;
    }
    let mut body = body.trim_end();
    let mut failure = StartupFailure::Other;
    if let Some((diagnostic, metadata)) = body.rsplit_once('\n') {
        if let Some(formats) = metadata.strip_prefix("store-newer found=") {
            body = diagnostic;
            if formats
                .split_once(" supported=")
                .and_then(|(found, supported)| {
                    Some(found.parse::<u32>().ok()? > supported.parse::<u32>().ok()?)
                })
                .unwrap_or(false)
            {
                failure = StartupFailure::Newer;
            }
        } else if let Some(from) = metadata.strip_prefix("store-migration-required from=")
            && let Ok(from) = from.parse()
        {
            body = diagnostic;
            failure = StartupFailure::MigrationRequired(from);
        }
    }
    let body: String = body
        .chars()
        .filter(|character| *character == '\n' || *character == '\t' || !character.is_control())
        .collect();
    let body = body.trim_end();
    (!body.is_empty()).then(|| (body.to_owned(), failure))
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    ) || cfg!(windows) && error.raw_os_error() == Some(231)
}

#[cfg(all(test, unix))]
mod starting_note_tests {
    use super::another_daemon_starting;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn a_progress_note_names_another_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dimcode.sqlite.startup");
        let write = |pid: u32, body: &str| {
            fs::write(
                &path,
                format!("dimcode-startup-progress v1 pid={pid}\n{body}\n"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(4242, "store-upgrade from=34 to=36 progress=1");
        assert_eq!(another_daemon_starting(&path), Some(4242));
        write(4242, "assembly progress=1");
        assert_eq!(another_daemon_starting(&path), Some(4242));
        write(std::process::id(), "assembly progress=2");
        assert_eq!(another_daemon_starting(&path), None);
        assert_eq!(another_daemon_starting(&dir.path().join("missing")), None);
    }
}

#[cfg(test)]
mod web_assets_tests {
    use super::web_assets_in;

    #[test]
    fn the_frontend_is_found_in_order() {
        let root = std::env::temp_dir().join(format!("dim-web-lookup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (configured, beside, home) = (root.join("dev"), root.join("pkg"), root.join("home"));
        let exe = beside.join("bin").join("dimcode");
        for dir in [&configured, &beside.join("web"), &home.join("web")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(
            web_assets_in(Some(configured.clone().into()), &exe, &home),
            None
        );
        std::fs::write(home.join("web/index.html"), "").unwrap();
        assert_eq!(
            web_assets_in(Some(configured.clone().into()), &exe, &home),
            Some(home.join("web"))
        );
        std::fs::write(beside.join("web/index.html"), "").unwrap();
        assert_eq!(web_assets_in(None, &exe, &home), Some(beside.join("web")));
        std::fs::write(configured.join("index.html"), "").unwrap();
        assert_eq!(
            web_assets_in(Some(configured.clone().into()), &exe, &home),
            Some(configured.clone())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, unix))]
mod same_file_tests {
    use super::same_file;
    use std::fs;

    #[test]
    fn links_name_the_same_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("dimcode");
        fs::write(&file, "binary").unwrap();
        let hard = root.path().join("dimcode-server");
        fs::hard_link(&file, &hard).unwrap();
        let symlink = root.path().join("dimcode-link");
        std::os::unix::fs::symlink(&file, &symlink).unwrap();
        let copy = root.path().join("copy");
        fs::copy(&file, &copy).unwrap();

        assert!(same_file(&file, &hard), "hard link");
        assert!(same_file(&file, &symlink), "symlink");
        assert!(same_file(&hard, &symlink), "link and symlink");
        assert!(!same_file(&file, &copy), "copy");
        assert!(
            !same_file(&file, &root.path().join("missing")),
            "missing path"
        );
    }
}

#[cfg(test)]
mod progress_note_tests {
    use super::{
        ProgressKind, ProgressNote, ProgressReport, ProgressWatch, UpgradeStage, read_progress_note,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn note_path(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "dim-progress-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root.join("dimcode.sqlite.startup")
    }

    fn write(path: &Path, body: &str) {
        std::fs::write(
            path,
            format!(
                "dimcode-startup-progress v1 pid={}\n{body}\n",
                std::process::id()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn note(name: &str, body: &str) -> Option<ProgressNote> {
        let path = note_path(name);
        write(&path, body);
        let note = read_progress_note(&path);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        note
    }

    fn upgrade(note: ProgressNote) -> (u32, u32, Option<UpgradeStage>) {
        match note.kind {
            ProgressKind::StoreUpgrade { from, to, stage } => (from, to, stage),
            ProgressKind::Assembly => panic!("not a store upgrade"),
        }
    }

    #[test]
    fn a_progress_note_reads_the_stage_it_knows_and_ignores_the_rest() {
        let known = note(
            "known",
            "store-upgrade from=49 to=50 progress=7 stage=index",
        )
        .unwrap();
        assert_eq!(known.counter, 7);
        assert_eq!(upgrade(known), (49, 50, Some(UpgradeStage::Index)));

        let unknown = note(
            "unknown",
            "store-upgrade from=49 to=50 progress=8 stage=compacting future=value",
        )
        .unwrap();
        assert_eq!(unknown.counter, 8);
        assert_eq!(
            upgrade(unknown),
            (49, 50, None),
            "a stage this client cannot show is not a stage it shows as something else"
        );

        let older = note("older", "store-upgrade from=49 to=50 progress=9").unwrap();
        assert_eq!(older.counter, 9);
        assert_eq!(
            upgrade(older),
            (49, 50, None),
            "a daemon from before stages names none"
        );
        for stage in ["images", "verify"] {
            let read = note(
                stage,
                &format!("store-upgrade from=49 to=50 progress=1 stage={stage}"),
            )
            .unwrap();
            assert!(upgrade(read).2.is_some(), "{stage}");
        }
        assert!(note("broken", "store-upgrade from=49 to=50").is_none());
    }

    #[test]
    fn a_progress_note_reads_assembly_progress_without_upgrade_fields() {
        let assembly = note("assembly", "assembly progress=7 future=value").unwrap();
        assert_eq!(assembly.counter, 7);
        assert!(matches!(assembly.kind, ProgressKind::Assembly));
        assert!(note("assembly-without-counter", "assembly").is_none());
    }

    #[test]
    fn a_new_note_kind_starts_a_new_counter_series() {
        let path = note_path("kind-change");
        write(&path, "store-upgrade from=49 to=50 progress=9");
        let mut watch = ProgressWatch::default();
        let mut deadline = tokio::time::Instant::now();
        assert!(matches!(
            watch.observe(
                &path,
                Some(std::process::id()),
                &mut deadline,
                Duration::from_secs(10)
            ),
            Some(ProgressReport::StoreUpgrade(_))
        ));
        write(&path, "assembly progress=1");
        assert!(matches!(
            watch.observe(
                &path,
                Some(std::process::id()),
                &mut deadline,
                Duration::from_secs(10)
            ),
            Some(ProgressReport::Assembly)
        ));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_stage_change_keeps_the_upgrade_series() {
        let path = note_path("stage-change-series");
        let pid = Some(std::process::id());
        let timeout = Duration::from_secs(10);
        let mut deadline = tokio::time::Instant::now();
        let mut watch = ProgressWatch::default();
        write(&path, "store-upgrade from=49 to=50 progress=1 stage=images");
        let first = match watch.observe(&path, pid, &mut deadline, timeout) {
            Some(ProgressReport::StoreUpgrade(upgrade)) => upgrade,
            _ => panic!("the first note is a store upgrade"),
        };
        std::thread::sleep(Duration::from_millis(1100));
        write(&path, "store-upgrade from=49 to=50 progress=2 stage=index");
        let second = match watch.observe(&path, pid, &mut deadline, timeout) {
            Some(ProgressReport::StoreUpgrade(upgrade)) => upgrade,
            _ => panic!("the next note is the same upgrade"),
        };
        assert_eq!(second.stage, Some(UpgradeStage::Index));
        assert!(
            second.elapsed >= first.elapsed + Duration::from_secs(1),
            "the elapsed time continues across the stage change: {:?}",
            second.elapsed
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_note_that_is_not_a_progress_note_is_no_report() {
        assert!(note("no-counter", "store-upgrade from=49 to=50").is_none());
        assert!(note("no-kind", "something-else from=49 to=50 progress=1").is_none());
    }
}

#[cfg(all(test, unix))]
mod hello_fallback_tests {
    use super::{ConnectionConfig, Server, StartupWait, connect_negotiating};
    use crate::locale::Locale;
    use serde_json::{Value, json};
    use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };

    #[tokio::test]
    async fn a_hello_with_features_falls_back_once_for_an_older_daemon() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            let first: Value =
                serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(
                first["params"]["features"],
                json!([
                    "session.mcp.identity",
                    "session.approval.tool",
                    "session.approval.grant",
                    "session.approval.turn"
                ])
            );
            let refused = json!({"jsonrpc":"2.0","id":first["id"],"error":{
                "code":-32602,"message":"Invalid params","data":{"appError":"invalid_params"}
            }});
            write
                .write_all(format!("{refused}\n").as_bytes())
                .await
                .unwrap();
            let second: Value =
                serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            assert!(second["params"].get("features").is_none(), "{second}");
            let reply = json!({"jsonrpc":"2.0","id":second["id"],"result":{
                "instanceId":"fixture","serverVersion":"fixture","protocolVersion":4,
                "daemonProfile":{"kind":"product"},
                "features":["session.create","session.history","session.mcp.identity","session.approval.tool"]
            }});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        });
        let config = ConnectionConfig {
            endpoint,
            server: Server {
                program: PathBuf::from("dimcode"),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dimcode",
            protocol_version: 4,
        };
        let startup_note = home.path().join("dimcode.sqlite.startup");
        let mut wait = StartupWait::new(&startup_note, Duration::from_secs(5), Locale::En);
        let client = connect_negotiating(&config, false, false, &mut wait)
            .await
            .unwrap()
            .expect("the fixture daemon answers");
        assert!(client.offers("session.mcp.identity"));
        assert!(client.offers("session.approval.tool"));
        drop(client);
        server.await.unwrap();
    }
}

#[cfg(all(test, unix))]
mod closing_retry_tests {
    use super::{
        ConnectionConfig, RpcError, Server, StartupWait, connect_negotiating_with_features,
        is_transient_closing_error,
    };
    use crate::locale::Locale;
    use serde_json::{Value, json};
    use std::{io, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };

    fn test_config(endpoint: PathBuf) -> ConnectionConfig {
        ConnectionConfig {
            endpoint,
            server: Server {
                program: PathBuf::from("dimcode"),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dimcode",
            protocol_version: 4,
        }
    }

    #[test]
    fn closing_error_classifier_excludes_service_reloading() {
        let draining: crate::Error = Box::new(RpcError {
            code: -32000,
            message: "Server is draining for shutdown".into(),
            data: Some(json!({"appError": "daemon_draining"})),
        });
        assert!(is_transient_closing_error(&draining, false));
        assert!(is_transient_closing_error(&draining, true));

        let shutting_down: crate::Error = Box::new(RpcError {
            code: -32603,
            message: "Server is shutting down".into(),
            data: None,
        });
        assert!(is_transient_closing_error(&shutting_down, false));
        assert!(is_transient_closing_error(&shutting_down, true));

        for kind in [
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
        ] {
            let err: crate::Error = Box::new(io::Error::new(kind, "disconnect"));
            assert!(!is_transient_closing_error(&err, false));
            assert!(is_transient_closing_error(&err, true));
        }

        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidData,
            io::ErrorKind::TimedOut,
            io::ErrorKind::Other,
        ] {
            let err: crate::Error = Box::new(io::Error::new(kind, "non-disconnect"));
            assert!(!is_transient_closing_error(&err, false));
            assert!(!is_transient_closing_error(&err, true));
        }

        let reloading: crate::Error = Box::new(RpcError {
            code: -32000,
            message: "The App Server is reloading".into(),
            data: Some(json!({"appError": "service_reloading"})),
        });
        assert!(!is_transient_closing_error(&reloading, false));
        assert!(!is_transient_closing_error(&reloading, true));

        let protocol: crate::Error = Box::new(RpcError {
            code: -32000,
            message: "Unsupported protocol version".into(),
            data: Some(json!({"appError": "protocol_version"})),
        });
        assert!(!is_transient_closing_error(&protocol, false));

        let internal: crate::Error = Box::new(RpcError {
            code: -32603,
            message: "Internal error".into(),
            data: None,
        });
        assert!(!is_transient_closing_error(&internal, false));
    }

    #[tokio::test]
    async fn hello_retries_transient_closing_errors_and_recovers() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = tokio::spawn(async move {
            let responses = [
                Some(json!({
                    "code": -32000,
                    "message": "Server is draining for shutdown",
                    "data": {"appError": "daemon_draining"}
                })),
                Some(json!({
                    "code": -32603,
                    "message": "Server is shutting down"
                })),
                None,
            ];
            for response in responses {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut read = BufReader::new(read).lines();
                let hello: Value =
                    serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
                if let Some(error) = response {
                    let frame = json!({"jsonrpc":"2.0","id":hello["id"],"error":error});
                    write
                        .write_all(format!("{frame}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            let hello: Value =
                serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            let reply = json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "fixture",
                    "serverVersion": "fixture",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": ["session.create", "session.history"]
                }
            });
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        });
        let config = test_config(endpoint);
        let startup_note = home.path().join("dimcode.sqlite.startup");
        let mut wait = StartupWait::new(&startup_note, Duration::from_secs(5), Locale::En);
        let client = connect_negotiating_with_features(&config, false, true, true, &mut wait, &[])
            .await
            .unwrap()
            .expect("the daemon recovers after transient closing errors");
        assert_eq!(client.server_version(), "fixture");
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn hello_returns_none_when_draining_daemon_exits() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let sock_path = endpoint.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            let hello: Value =
                serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            let frame = json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "error": {
                    "code": -32000,
                    "message": "Server is draining for shutdown",
                    "data": {"appError": "daemon_draining"}
                }
            });
            write
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
            drop(write);
            drop(read);
            drop(listener);
            std::fs::remove_file(&sock_path).unwrap();
        });
        let config = test_config(endpoint);
        let startup_note = home.path().join("dimcode.sqlite.startup");
        let mut wait = StartupWait::new(&startup_note, Duration::from_secs(5), Locale::En);
        let client = connect_negotiating_with_features(&config, false, true, true, &mut wait, &[])
            .await
            .unwrap();
        assert!(client.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn hello_does_not_retry_service_reloading() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = test_config(endpoint);
        let startup_note = home.path().join("dimcode.sqlite.startup");
        let mut wait = StartupWait::new(&startup_note, Duration::from_secs(5), Locale::En);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            let hello: Value =
                serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            let frame = json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "error": {
                    "code": -32000,
                    "message": "The App Server is reloading",
                    "data": {"appError": "service_reloading"}
                }
            });
            write
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
            assert!(read.next_line().await.unwrap().is_none());
            listener
        });
        let error =
            match connect_negotiating_with_features(&config, false, true, true, &mut wait, &[])
                .await
            {
                Ok(_) => panic!("service_reloading on hello must fail"),
                Err(error) => error,
            };
        assert_eq!(crate::client::app_error(&error), Some("service_reloading"));
        let listener = server.await.unwrap().into_std().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(matches!(
            listener.accept(),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        ));
    }

    #[tokio::test]
    async fn hello_does_not_retry_mid_greeting_disconnect_without_shutdown() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = test_config(endpoint);
        let startup_note = home.path().join("dimcode.sqlite.startup");
        let mut wait = StartupWait::new(&startup_note, Duration::from_secs(5), Locale::En);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            let _hello = read.next_line().await.unwrap().unwrap();
            drop(write);
            drop(read);
            listener
        });
        let error =
            match connect_negotiating_with_features(&config, false, true, true, &mut wait, &[])
                .await
            {
                Ok(_) => panic!("mid-greeting EOF without shutdown must fail fast"),
                Err(error) => error,
            };
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::UnexpectedEof)
        );
        let listener = server.await.unwrap().into_std().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(matches!(
            listener.accept(),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        ));
    }
}

#[cfg(test)]
mod startup_failure_tests {
    use super::*;

    #[test]
    fn an_installed_entry_point_reads_as_typed_and_a_spaced_path_as_a_shell_call() {
        assert_eq!(invocation_word("dima"), "dima");
        let spaced = invocation_word("C:\\Program Files\\dimcode\\dimcode.exe");
        assert_eq!(
            spaced,
            if cfg!(windows) {
                format!(
                    "& {}",
                    shell_word("C:\\Program Files\\dimcode\\dimcode.exe")
                )
            } else {
                shell_word("C:\\Program Files\\dimcode\\dimcode.exe")
            }
        );
        assert!(spaced.contains(' '), "{spaced}");
        assert_eq!(
            shell_word("C:\\O'Brien\\x y"),
            if cfg!(windows) {
                "'C:\\O''Brien\\x y'"
            } else {
                "'C:\\O'\\''Brien\\x y'"
            }
        );
    }

    #[test]
    fn a_windows_socket_code_becomes_a_cause_with_the_os_text_kept() {
        let error: crate::Error = io::Error::from_raw_os_error(10055).into();
        let text = startup_failure_text(&error);
        assert!(text.starts_with("Cannot reach the App Server: "), "{text}");
        assert!(text.contains("WSAENOBUFS"), "{text}");
        assert!(text.contains("os error 10055"), "{text}");
    }

    #[test]
    fn a_socket_error_behind_another_error_is_still_named() {
        #[derive(Debug)]
        struct Attach(std::io::Error);
        impl std::fmt::Display for Attach {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("attach failed")
            }
        }
        impl std::error::Error for Attach {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let error: crate::Error = Box::new(Attach(io::Error::from_raw_os_error(10061)));
        let text = startup_failure_text(&error);
        assert!(
            text.contains("WSAECONNREFUSED") && text.contains("10061"),
            "{text}"
        );
    }

    #[test]
    fn any_other_startup_error_reads_as_itself() {
        let error: crate::Error = "Session was created by protocol version 5".into();
        assert_eq!(
            startup_failure_text(&error),
            "Session was created by protocol version 5"
        );
    }

    #[test]
    fn startup_failure_prefers_per_pid_note_over_stale_legacy_shared_note() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("dimcode.sqlite.startup");
        let pid = std::process::id();
        let per_pid = startup_failure_note_for(&shared, pid);
        let stale_shared = format!(
            "dimcode-startup-failure v1 pid={pid}\nCannot open native store /legacy-shared.\n  Store format: v999999\n"
        );
        let current_per_pid = format!(
            "dimcode-startup-failure v1 pid={pid}\nCannot open native store /current.\n  Store format: v34\n"
        );
        std::fs::write(&shared, &stale_shared).unwrap();
        std::fs::write(&per_pid, &current_per_pid).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&per_pid, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let (body, kind) = startup_failure(&shared, pid)
            .expect("current per-pid startup failure note must be consumed");
        assert!(body.contains("Store format: v34"), "{body}");
        assert!(body.contains("/current"), "{body}");
        assert!(!body.contains("/legacy-shared"), "{body}");
        assert!(matches!(kind, StartupFailure::Other));
        assert!(
            !per_pid.exists(),
            "consumed per-pid startup failure note must be removed"
        );
        assert_eq!(
            std::fs::read_to_string(&shared).unwrap(),
            stale_shared,
            "reading startup failure must leave the shared startup note untouched"
        );
    }
}
