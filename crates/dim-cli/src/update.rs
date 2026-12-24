#[cfg(unix)]
mod staged;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

const PACKAGE: &str = "dimcode";
const ALPHA_PACKAGE: &str = "dimcode-alpha";
const ALPHA_COMMAND: &str = "dima";
const REGISTRY: &str = "https://registry.npmjs.org";
const TIMEOUT: Duration = Duration::from_secs(4);

fn timeout() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var_os("DIM_TEST_UPDATE_TIMEOUT_MS")
        .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
    {
        return Duration::from_millis(millis);
    }
    TIMEOUT
}
const SKIP_FILE: &str = "upgrade-skip.json";

#[derive(Debug, Clone)]
pub struct Offer {
    pub current: String,
    pub version: String,
    pub manual: String,
    pub direct: bool,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq)]
pub struct Recovery {
    pub skipped: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub version: String,
    pub program: PathBuf,
    pub manager: Manager,
    pub directory: PathBuf,
    pub package: String,
    #[cfg(unix)]
    recovery: Option<Recovery>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Manager {
    #[cfg(unix)]
    Staged,
    InPlace {
        arguments: Vec<String>,
    },
}

impl Install {
    fn spec(&self) -> String {
        format!("{}@{}", self.package, self.version)
    }

    #[cfg(unix)]
    fn staging_command(&self, prefix: &Path) -> Vec<String> {
        let globalconfig = self.directory.join("etc").join("npmrc");
        vec![
            "install".to_owned(),
            "-g".to_owned(),
            "--prefer-online".to_owned(),
            "--prefix".to_owned(),
            prefix.to_string_lossy().into_owned(),
            "--globalconfig".to_owned(),
            globalconfig.to_string_lossy().into_owned(),
            self.spec(),
        ]
    }

    fn in_place_command(&self) -> Vec<String> {
        match &self.manager {
            #[cfg(unix)]
            Manager::Staged => self.staging_command(&self.directory),
            Manager::InPlace { arguments } => {
                arguments.iter().cloned().chain([self.spec()]).collect()
            }
        }
    }

    #[cfg(test)]
    pub fn command_line(&self) -> String {
        let program = self.program.file_name().unwrap_or(self.program.as_os_str());
        std::iter::once(program.to_string_lossy().into_owned())
            .chain(self.in_place_command())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub fn enabled() -> bool {
    let is = |name: &str, value: &str| std::env::var_os(name).is_some_and(|v| v == value);
    !is("DIMCODE_UPDATE_CHECK", "0")
        && !is("DIMCODE_DISABLE_AUTOUPDATE", "1")
        && !is("DIMCODE_AUTOUPDATE", "0")
}

pub fn registry() -> String {
    std::env::var("DIMCODE_NPM_REGISTRY")
        .map(|registry| registry.trim_end_matches('/').to_owned())
        .unwrap_or_else(|_| REGISTRY.to_owned())
}

fn package() -> Result<String, String> {
    if channel(env!("CARGO_PKG_VERSION")) == "nightly" {
        return Err("To update this nightly, run: curl -fsSL https://raw.githubusercontent.com/arcships/dim/main/scripts/install-nightly.sh | sh".to_owned());
    }
    if let Some(package) = std::env::var_os("DIMCODE_NPM_PACKAGE") {
        return match package.to_str() {
            Some(PACKAGE) => Ok(PACKAGE.to_owned()),
            Some(ALPHA_PACKAGE) => Ok(ALPHA_PACKAGE.to_owned()),
            _ => Err("DIMCODE_NPM_PACKAGE must be dimcode or dimcode-alpha".to_owned()),
        };
    }
    let alpha = channel(env!("CARGO_PKG_VERSION")) == "alpha";
    Ok((if alpha { ALPHA_PACKAGE } else { PACKAGE }).to_owned())
}

pub fn channel(version: &str) -> &str {
    match prerelease(version) {
        Some((identifier, _)) => identifier,
        None => "latest",
    }
}

fn prerelease(version: &str) -> Option<(&str, u64)> {
    let (_, tail) = version.split_once('-')?;
    let (identifier, number) = tail.split_once('.')?;
    Some((identifier, number.parse().ok()?))
}

fn release(version: &str) -> Option<[u64; 3]> {
    let core = version.split('-').next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let (Some(Some(a)), Some(Some(b)), Some(Some(c)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some([a, b, c])
}

pub fn newer(current: &str, candidate: &str) -> bool {
    let (Some(now), Some(next)) = (release(current), release(candidate)) else {
        return false;
    };
    if next != now {
        return next > now;
    }
    match (prerelease(current), prerelease(candidate)) {
        (Some((a, n)), Some((b, m))) => a == b && m > n,
        _ => false,
    }
}

fn manual(package: &str, current: &str) -> String {
    match channel(current) {
        "latest" => format!("npm i -g {package}"),
        tag => format!("npm i -g {package}@{tag}"),
    }
}

fn installer(exe: &Path, package: &str, version: &str) -> Option<Install> {
    let path = exe.to_string_lossy().replace('\\', "/");
    let (program, manager, directory) =
        if let Some((prefix, _)) = path.split_once("/.bun/install/global/node_modules/") {
            (
                "bun".into(),
                in_place(&["add", "-g"]),
                Path::new(prefix).join(".bun/install/global"),
            )
        } else if let Some((prefix, _)) = path.split_once("/.volta/") {
            (
                "volta".into(),
                in_place(&["install"]),
                Path::new(prefix).join(".volta"),
            )
        } else if let Some((prefix, _)) = path.split_once("/pnpm/global/") {
            (
                manager_program("pnpm"),
                in_place(&["add", "-g"]),
                Path::new(prefix).join("pnpm/global"),
            )
        } else if let Some((prefix, _)) = path.split_once("/.pnpm/") {
            let directory = Path::new(prefix);
            let directory = if directory.ends_with("node_modules") {
                directory.parent()?
            } else {
                directory
            };
            (
                manager_program("pnpm"),
                in_place(&["add", "-g"]),
                directory.to_path_buf(),
            )
        } else if let Some((prefix, _)) = path.split_once("/yarn/global/") {
            (
                manager_program("yarn"),
                in_place(&["global", "add"]),
                Path::new(prefix).join("yarn/global"),
            )
        } else {
            let marker = if cfg!(windows) {
                "/node_modules/"
            } else {
                "/lib/node_modules/"
            };
            let (prefix, _) = path.split_once(marker)?;
            let npm = if cfg!(windows) {
                Path::new(prefix).join("npm.cmd")
            } else {
                Path::new(prefix).join("bin").join("npm")
            };
            let npm = if npm.is_file() {
                npm
            } else {
                manager_program("npm")
            };
            #[cfg(windows)]
            let manager = in_place(&["install", "-g", "--prefer-online", "--prefix", prefix]);
            #[cfg(unix)]
            let manager = Manager::Staged;
            (npm, manager, PathBuf::from(prefix))
        };
    Some(Install {
        version: version.to_owned(),
        program,
        manager,
        directory,
        package: package.to_owned(),
        #[cfg(unix)]
        recovery: None,
    })
}

fn manager_program(command: &str) -> PathBuf {
    #[cfg(windows)]
    {
        manager_program_in(
            command,
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        )
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(command)
    }
}

#[cfg(windows)]
fn manager_program_in(command: &str, directories: impl Iterator<Item = PathBuf>) -> PathBuf {
    const EXTENSIONS: [&str; 4] = [".exe", ".cmd", ".bat", ".com"];
    for directory in directories {
        for extension in EXTENSIONS {
            if directory.join(format!("{command}{extension}")).is_file() {
                return PathBuf::from(format!("{command}{extension}"));
            }
        }
    }
    PathBuf::from(command)
}

fn in_place(arguments: &[&str]) -> Manager {
    Manager::InPlace {
        arguments: arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect(),
    }
}

fn upgrade_tag(version: &str, release: bool) -> Option<&str> {
    release.then_some(channel(version))
}

pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

static LAUNCH_EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(crate) fn launch_exe() -> std::io::Result<PathBuf> {
    if let Some(exe) = LAUNCH_EXE.get() {
        return Ok(exe.clone());
    }
    let exe = std::env::current_exe()?;
    let _ = LAUNCH_EXE.set(exe.clone());
    Ok(exe)
}

pub async fn available(home: &Path, current: &str) -> Option<Offer> {
    let tag = upgrade_tag(current, dim_agent_capabilities::build::release())?;
    let package = package().ok()?;
    let version = channel_version(&package, tag).await.ok()?;
    if !newer(current, &version) || skipped(home).as_deref() == Some(version.as_str()) {
        return None;
    }
    let exe = launch_exe().ok()?;
    Some(offer(&exe, &package, current, version))
}

fn offer(exe: &Path, package: &str, current: &str, version: String) -> Offer {
    let direct = installer(exe, package, &version).is_some();
    Offer {
        current: current.to_owned(),
        manual: if direct {
            update_command(package)
        } else {
            manual(package, current)
        },
        version,
        direct,
    }
}

pub async fn check(current: &str) -> Result<Option<Offer>, String> {
    let package = package()?;
    let Some(tag) = upgrade_tag(current, dim_agent_capabilities::build::release()) else {
        return Err(not_installable(&package, current));
    };
    let version = channel_version(&package, tag)
        .await
        .map_err(|error| format!("Cannot check for updates: {error}"))?;
    if !newer(current, &version) {
        return Ok(None);
    }
    let exe = launch_exe().map_err(|error| error.to_string())?;
    Ok(Some(offer(&exe, &package, current, version)))
}

async fn channel_version(package: &str, tag: &str) -> crate::Result<String> {
    let client = reqwest::Client::builder().timeout(timeout()).build()?;
    let tags: serde_json::Value = client
        .get(format!("{}/-/package/{package}/dist-tags", registry()))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let version = tags
        .get(tag)
        .and_then(serde_json::Value::as_str)
        .filter(|version| {
            release(version).is_some()
                && channel(version) == tag
                && (!version.contains('-') || prerelease(version).is_some())
        })
        .ok_or_else(|| format!("The registry has no valid {tag} version of {package}"))?;
    Ok(version.to_owned())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) async fn recover_startup(
    home: &Path,
    invocation: &str,
    store: &crate::client::NewerStore,
) -> crate::Result<i32> {
    use std::os::unix::process::CommandExt;

    if !dim_agent_capabilities::build::release()
        || !enabled()
        || !std::io::stderr().is_terminal()
        || std::env::var_os(crate::client::STARTUP_RETRY).is_some()
    {
        return Err(Box::new(store.clone()));
    }
    let package = package()?;
    let current = dim_agent_capabilities::build::VERSION;
    let tag = channel(current);
    let executable = launch_exe()?;
    let Some(mut installation) = installer(&executable, &package, tag) else {
        return Err(Box::new(store.clone()));
    };
    if installation.manager != Manager::Staged
        || !executable.starts_with(
            installation
                .directory
                .join("lib/node_modules")
                .join(&package),
        )
    {
        return Err(Box::new(store.clone()));
    }

    eprintln!("{}", crate::sanitize::safe(&store.diagnostic));
    eprintln!("Checking {package} on the {tag} channel...");
    let skipped = skipped(home);
    let result: crate::Result<i32> = async {
        let version = channel_version(&package, tag).await?;
        if !newer(current, &version) {
            return Err(format!("The {tag} channel has no release newer than {current}").into());
        }
        if skipped.as_deref() == Some(version.as_str()) {
            return Err(format!("{version} is marked as skipped").into());
        }
        let launcher = installation
            .directory
            .join("bin")
            .join(entry_point(&package));
        installation.recovery = Some(Recovery { skipped });
        let mut signals = crate::plugins::Signals::listen()?;
        run_install(installation, tag, invocation, &mut signals).await?;
        eprintln!("Restarting {}...", entry_point(&package));
        let error = std::process::Command::new(&launcher)
            .args(std::env::args_os().skip(1))
            .env(crate::client::STARTUP_RETRY, "1")
            .exec();
        Err(format!("Cannot restart {}: {error}", launcher.display()).into())
    }
    .await;
    result.map_err(|error| format!("Startup update failed: {error}").into())
}

fn entry_point(package: &str) -> &str {
    if package == ALPHA_PACKAGE {
        ALPHA_COMMAND
    } else {
        PACKAGE
    }
}

pub(crate) fn entry(exe: &std::path::Path) -> String {
    let Ok(package) = package() else {
        return exe.display().to_string();
    };
    match installer(exe, &package, dim_agent_capabilities::build::VERSION) {
        Some(_) => entry_point(&package).to_owned(),
        None => exe.display().to_string(),
    }
}

fn update_command(package: &str) -> String {
    format!("{} update", entry_point(package))
}

fn not_installable(package: &str, current: &str) -> String {
    format!(
        "Cannot update this installation automatically. For a package install, run: {}. For a source build, pull and rebuild the source.",
        manual(package, current)
    )
}

pub struct Orchestrated {
    pub stopped_daemon: bool,
    pub launcher: Option<PathBuf>,
    pub restart_launcher: Option<PathBuf>,
    pub outcome: OrchestratedOutcome,
}

pub enum OrchestratedOutcome {
    Updated,
    Cancelled(crate::Error),
    FailedStop(crate::Error),
    FailedInstall(crate::Error),
}

enum DaemonStop {
    Stopped,
    NotStopped,
    AlreadyCurrent,
}

async fn stop_daemon_for_update(
    options: &crate::args::Options,
    locale: crate::locale::Locale,
    drain_timeout: Duration,
    target_version: Option<&str>,
    signals: &mut crate::plugins::Signals,
) -> Result<DaemonStop, (bool, OrchestratedOutcome)> {
    if options.endpoint.is_some() {
        return Ok(DaemonStop::NotStopped);
    }
    match crate::client::stop_for_update(options, locale, drain_timeout, target_version, signals)
        .await
    {
        crate::client::StopOutcome::NoDaemon => Ok(DaemonStop::NotStopped),
        crate::client::StopOutcome::AlreadyCurrent => Ok(DaemonStop::AlreadyCurrent),
        crate::client::StopOutcome::Stopped => Ok(DaemonStop::Stopped),
        crate::client::StopOutcome::Cancelled { needs_daemon } => Err((
            needs_daemon,
            OrchestratedOutcome::Cancelled(INTERRUPTED.into()),
        )),
        crate::client::StopOutcome::Failed {
            error,
            needs_daemon,
        } => Err((needs_daemon, OrchestratedOutcome::FailedStop(error))),
    }
}

pub async fn run_orchestrated(
    options: &crate::args::Options,
    locale: crate::locale::Locale,
    drain_timeout: Duration,
    invocation: &str,
    signals: &mut crate::plugins::Signals,
) -> Orchestrated {
    let package = match package() {
        Ok(package) => package,
        Err(error) => {
            return Orchestrated {
                stopped_daemon: false,
                launcher: None,
                restart_launcher: None,
                outcome: OrchestratedOutcome::FailedInstall(error.into()),
            };
        }
    };
    let current = dim_agent_capabilities::build::VERSION;
    let tag = channel(current);
    let executable = match launch_exe() {
        Ok(exe) => exe,
        Err(error) => {
            return Orchestrated {
                stopped_daemon: false,
                launcher: None,
                restart_launcher: None,
                outcome: OrchestratedOutcome::FailedInstall(error.into()),
            };
        }
    };
    let Some(installation) = installer(&executable, &package, tag) else {
        return Orchestrated {
            stopped_daemon: false,
            launcher: None,
            restart_launcher: None,
            outcome: OrchestratedOutcome::FailedInstall(not_installable(&package, current).into()),
        };
    };
    let restart_launcher = staged_launcher(&installation);
    let launcher = restart_launcher.clone().or(Some(executable));
    match installation.manager {
        #[cfg(unix)]
        Manager::Staged => {
            let staging_lock = {
                let invocation = invocation.to_owned();
                let installation = installation.clone();
                match run_with_progress(&package, tag, false, signals, |cancel| async move {
                    lease_file(&installation, STAGING_LOCK_FILE, &invocation, &cancel).await
                })
                .await
                {
                    Ok(lock) => lock,
                    Err(ProgressError::Cancelled(error)) => {
                        return Orchestrated {
                            stopped_daemon: false,
                            launcher,
                            restart_launcher,
                            outcome: OrchestratedOutcome::Cancelled(error),
                        };
                    }
                    Err(ProgressError::Failed(error)) => {
                        return Orchestrated {
                            stopped_daemon: false,
                            launcher,
                            restart_launcher,
                            outcome: OrchestratedOutcome::FailedInstall(error),
                        };
                    }
                }
            };
            let prepared = match run_with_progress(&package, tag, true, signals, |cancel| {
                let installation = installation.clone();
                async move { staged::prepare(&installation, &cancel).await }
            })
            .await
            {
                Ok(prepared) => prepared,
                Err(ProgressError::Cancelled(error)) => {
                    drop(staging_lock);
                    return Orchestrated {
                        stopped_daemon: false,
                        launcher,
                        restart_launcher,
                        outcome: OrchestratedOutcome::Cancelled(error),
                    };
                }
                Err(ProgressError::Failed(error)) => {
                    drop(staging_lock);
                    return Orchestrated {
                        stopped_daemon: false,
                        launcher,
                        restart_launcher,
                        outcome: OrchestratedOutcome::FailedInstall(error),
                    };
                }
            };
            let (stopped_daemon, already_current) = match stop_daemon_for_update(
                options,
                locale,
                drain_timeout,
                Some(prepared.version()),
                signals,
            )
            .await
            {
                Ok(DaemonStop::Stopped) => (true, false),
                Ok(DaemonStop::NotStopped) => (false, false),
                Ok(DaemonStop::AlreadyCurrent) => (false, true),
                Err((stopped_daemon, outcome)) => {
                    prepared.abort();
                    drop(staging_lock);
                    return Orchestrated {
                        stopped_daemon,
                        launcher,
                        restart_launcher,
                        outcome,
                    };
                }
            };
            if already_current && staged::is_installed_at_least(&installation, prepared.version()) {
                prepared.abort();
                drop(staging_lock);
                if let Err(error) = write_updated(&package, tag, &[]) {
                    return Orchestrated {
                        stopped_daemon: false,
                        launcher,
                        restart_launcher,
                        outcome: OrchestratedOutcome::FailedInstall(error.into()),
                    };
                }
                return Orchestrated {
                    stopped_daemon: false,
                    launcher,
                    restart_launcher,
                    outcome: OrchestratedOutcome::Updated,
                };
            }
            let own = LEASE.lock().unwrap().take();
            drop(own);
            let commit_result = {
                let invocation = invocation.to_owned();
                run_with_progress(&package, tag, false, signals, |cancel| {
                    let installation = installation.clone();
                    async move {
                        commit_staged(&installation, prepared, &invocation, &cancel).await
                    }
                })
                .await
            };
            drop(staging_lock);
            match commit_result {
                Ok(warnings) => {
                    if let Err(error) = write_updated(&package, tag, &warnings) {
                        return Orchestrated {
                            stopped_daemon,
                            launcher,
                            restart_launcher,
                            outcome: OrchestratedOutcome::FailedInstall(error.into()),
                        };
                    }
                    Orchestrated {
                        stopped_daemon,
                        launcher,
                        restart_launcher,
                        outcome: OrchestratedOutcome::Updated,
                    }
                }
                Err(ProgressError::Cancelled(error)) => Orchestrated {
                    stopped_daemon,
                    launcher,
                    restart_launcher,
                    outcome: OrchestratedOutcome::Cancelled(error),
                },
                Err(ProgressError::Failed(error)) => Orchestrated {
                    stopped_daemon,
                    launcher,
                    restart_launcher,
                    outcome: OrchestratedOutcome::FailedInstall(error),
                },
            }
        }
        Manager::InPlace { .. } => {
            let stopped_daemon =
                match stop_daemon_for_update(options, locale, drain_timeout, None, signals).await {
                    Ok(DaemonStop::Stopped) => true,
                    Ok(DaemonStop::NotStopped | DaemonStop::AlreadyCurrent) => false,
                    Err((stopped_daemon, outcome)) => {
                        return Orchestrated {
                            stopped_daemon,
                            launcher,
                            restart_launcher,
                            outcome,
                        };
                    }
                };
            let invocation = invocation.to_owned();
            let result = run_with_progress(&package, tag, true, signals, |cancel| {
                let installation = installation.clone();
                async move { install(installation, &invocation, cancel).await }
            })
            .await;
            match result {
                Ok(warnings) => {
                    if let Err(error) = write_updated(&package, tag, &warnings) {
                        return Orchestrated {
                            stopped_daemon,
                            launcher,
                            restart_launcher,
                            outcome: OrchestratedOutcome::FailedInstall(error.into()),
                        };
                    }
                    Orchestrated {
                        stopped_daemon,
                        launcher,
                        restart_launcher,
                        outcome: OrchestratedOutcome::Updated,
                    }
                }
                Err(ProgressError::Cancelled(error)) => Orchestrated {
                    stopped_daemon,
                    launcher,
                    restart_launcher,
                    outcome: OrchestratedOutcome::Cancelled(error),
                },
                Err(ProgressError::Failed(error)) => Orchestrated {
                    stopped_daemon,
                    launcher,
                    restart_launcher,
                    outcome: OrchestratedOutcome::FailedInstall(error),
                },
            }
        }
    }
}

fn staged_launcher(installation: &Install) -> Option<PathBuf> {
    #[cfg(unix)]
    let staged = installation.manager == Manager::Staged;
    #[cfg(not(unix))]
    let staged = false;
    staged.then(|| {
        installation
            .directory
            .join("bin")
            .join(entry_point(&installation.package))
    })
}

pub fn restart_launcher() -> Option<PathBuf> {
    let package = package().ok()?;
    let executable = launch_exe().ok()?;
    let installation = installer(&executable, &package, "x")?;
    staged_launcher(&installation)
}

pub fn entry_command() -> String {
    launch_exe().map_or_else(|_| PACKAGE.to_owned(), |exe| entry(&exe))
}

enum ProgressError {
    Cancelled(crate::Error),
    Failed(crate::Error),
}

async fn run_with_progress<T, Fut>(
    package: &str,
    tag: &str,
    announce: bool,
    signals: &mut crate::plugins::Signals,
    work: impl FnOnce(CancellationToken) -> Fut,
) -> Result<T, ProgressError>
where
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut stderr = std::io::stderr();
    let interactive = stderr.is_terminal();
    if !interactive && announce {
        writeln!(stderr, "Updating {package} on the {tag} channel...")
            .map_err(|error| ProgressError::Failed(error.into()))?;
    }
    let cancel = CancellationToken::new();
    let operation = work(cancel.clone());
    tokio::pin!(operation);
    let started = tokio::time::Instant::now();
    let mut progress = tokio::time::interval(Duration::from_millis(120));
    let mut output_error = None;
    let mut user_cancelled = false;
    let result = loop {
        tokio::select! {
            result = &mut operation => break result,
            _ = signals.received(), if !cancel.is_cancelled() => {
                user_cancelled = true;
                cancel.cancel();
            }
            _ = progress.tick(), if interactive && output_error.is_none() => {
                let elapsed = started.elapsed();
                let frame = ['|', '/', '-', '\\'][(elapsed.as_millis() / 120 % 4) as usize];
                let detail = crate::sanitize::safe_line(&format!("({tag}) · {}s", elapsed.as_secs()));
                let width = crossterm::terminal::size().map_or(80, |(width, _)| width);
                let label_width = usize::from(width).saturating_sub(
                    unicode_width::UnicodeWidthStr::width(detail.as_str()) + 4
                );
                let label = crate::sanitize::safe_line(&format!("Updating {package}"));
                let label = crate::ui::text::truncate_cells(&label, label_width);
                let text = format!("{frame} {label} {detail}");
                let text = crate::ui::text::truncate_cells(&text, width.saturating_sub(1).into());
                if let Err(error) = crossterm::execute!(stderr,
                    crossterm::cursor::MoveToColumn(0),
                    crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
                    crossterm::style::Print(text),
                ) {
                    output_error = Some(error);
                    cancel.cancel();
                }
            }
        }
    };
    if let Some(error) = output_error {
        return Err(ProgressError::Failed(
            match result {
                Ok(_) => format!("{error}; the update itself had finished"),
                Err(update) => format!("{error}; {update}"),
            }
            .into(),
        ));
    }
    if interactive {
        crossterm::execute!(
            stderr,
            crossterm::cursor::MoveToColumn(0),
            crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
        )
        .map_err(|error| ProgressError::Failed(error.into()))?;
    }
    match result {
        Ok(value) => Ok(value),
        Err(error) if user_cancelled => Err(ProgressError::Cancelled(error.into())),
        Err(error) => Err(ProgressError::Failed(error.into())),
    }
}

fn write_updated(package: &str, tag: &str, warnings: &[String]) -> std::io::Result<()> {
    let mut stderr = std::io::stderr();
    writeln!(stderr, "Updated {package} on the {tag} channel.")?;
    for warning in warnings {
        writeln!(stderr, "{warning}")?;
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn run_install(
    installation: Install,
    tag: &str,
    invocation: &str,
    signals: &mut crate::plugins::Signals,
) -> crate::Result<()> {
    let package = installation.package.clone();
    let invocation = invocation.to_owned();
    let warnings = run_with_progress(&package, tag, true, signals, |cancel| async move {
        install(installation, &invocation, cancel).await
    })
    .await
    .map_err(|error| match error {
        ProgressError::Cancelled(error) | ProgressError::Failed(error) => error,
    })?;
    write_updated(&package, tag, &warnings)?;
    Ok(())
}

const LOCK_FILE: &str = ".dimcode-update.lock";
#[cfg(unix)]
const STAGING_LOCK_FILE: &str = ".dimcode-staging.lock";
const INTERRUPTED: &str = "Update interrupted";
const LOCK_GRACE: Duration = Duration::from_secs(2);

static LEASE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

fn open_lock(directory: &Path, name: &str, create: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .write(create)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(directory.join(name))?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "Installation lock must be a regular file",
        ));
    }
    Ok(file)
}

fn shared(directory: &Path) -> Result<Option<std::fs::File>, String> {
    let path = directory.join(LOCK_FILE);
    let file = match open_lock(directory, LOCK_FILE, true)
        .or_else(|_| open_lock(directory, LOCK_FILE, false))
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Cannot register with installation {}: {error}. Make {LOCK_FILE} readable to every user of this installation",
                path.display()
            ));
        }
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err("An update is replacing this installation; retry after it finishes".to_owned())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error.to_string()),
    }
}

fn daemon_installation_directory(package: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let canonical = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
    if let Some(install) = installer(&canonical, package, "x") {
        return Some(install.directory);
    }
    let candidate = PathBuf::from(std::env::var_os(crate::client::SERVER_BINARY_ENV)?);
    if !crate::client::same_file(&candidate, &exe) {
        return None;
    }
    installer(&candidate, package, "x").map(|install| install.directory)
}

pub fn hold_installation() -> Result<(), String> {
    let Ok(package) = package() else {
        return Ok(());
    };
    let Some(directory) = daemon_installation_directory(&package) else {
        return Ok(());
    };
    *LEASE.lock().unwrap() = shared(&directory)?;
    Ok(())
}

pub fn hold_client_installation() -> Result<(), String> {
    let Ok(exe) = launch_exe() else {
        return Ok(());
    };
    let Ok(package) = package() else {
        return Ok(());
    };
    let Some(install) = installer(&exe, &package, "x") else {
        return Ok(());
    };
    #[cfg(unix)]
    if install.manager == Manager::Staged {
        return Ok(());
    }
    *LEASE.lock().unwrap() = shared(&install.directory)?;
    Ok(())
}

#[cfg(unix)]
async fn commit_staged(
    installation: &Install,
    prepared: staged::Prepared,
    invocation: &str,
    cancel: &CancellationToken,
) -> Result<Vec<String>, String> {
    let lock = match lease(installation, invocation, cancel).await {
        Ok(lock) => lock,
        Err(error) => {
            prepared.abort();
            return Err(error);
        }
    };
    let result = staged::commit(installation, prepared, cancel).await;
    drop(lock);
    result
}

pub async fn install(
    install: Install,
    invocation: &str,
    cancel: CancellationToken,
) -> Result<Vec<String>, String> {
    let own = LEASE.lock().unwrap().take();
    drop(own);
    let result = install_exclusive(&install, invocation, cancel).await;
    #[cfg(unix)]
    let keep_lease = install.manager != Manager::Staged;
    #[cfg(not(unix))]
    let keep_lease = true;
    if keep_lease {
        *LEASE.lock().unwrap() = shared(&install.directory).ok().flatten();
    }
    result
}

async fn install_exclusive(
    install: &Install,
    invocation: &str,
    cancel: CancellationToken,
) -> Result<Vec<String>, String> {
    match install.manager {
        #[cfg(unix)]
        Manager::Staged => {
            let staging_lock = lease_file(install, STAGING_LOCK_FILE, invocation, &cancel).await?;
            let prepared = match staged::prepare(install, &cancel).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    drop(staging_lock);
                    return Err(error);
                }
            };
            let result = commit_staged(install, prepared, invocation, &cancel).await;
            drop(staging_lock);
            result
        }
        Manager::InPlace { .. } => {
            let lock = lease(install, invocation, &cancel).await?;
            let result = run_manager(install, install.in_place_command(), cancel)
                .await
                .map(|()| Vec::new());
            drop(lock);
            result
        }
    }
}

async fn lease(
    install: &Install,
    invocation: &str,
    cancel: &CancellationToken,
) -> Result<std::fs::File, String> {
    lease_file(install, LOCK_FILE, invocation, cancel).await
}

async fn lease_file(
    install: &Install,
    name: &str,
    invocation: &str,
    cancel: &CancellationToken,
) -> Result<std::fs::File, String> {
    let path = install.directory.join(name);
    let lock = open_lock(&install.directory, name, true)
        .map_err(|error| format!("Cannot lock installation {}: {error}", path.display()))?;
    let deadline = tokio::time::Instant::now() + LOCK_GRACE;
    loop {
        if cancel.is_cancelled() {
            return Err(INTERRUPTED.to_owned());
        }
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::select! {
                    () = cancel.cancelled() => {}
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "DimCode is currently running (another window, server, or update is active).\nClose all DimCode windows, run `{invocation} daemon stop`, and try again."
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.to_string()),
        }
    }
}

async fn run_manager(
    install: &Install,
    args: Vec<String>,
    cancel: CancellationToken,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err(INTERRUPTED.to_owned());
    }
    let mut command = tokio::process::Command::new(&install.program);
    command.args(&args).stdin(std::process::Stdio::null());
    let mut tree = dim_agent_capabilities::host_platform::ProcessTree::spawn(command)
        .map_err(|error| format!("{}: {error}", install.program.display()))?;
    let mut stdout = tree.stdout();
    let mut stderr = tree.stderr();
    let mut errors = Vec::new();
    let mut sink = tokio::io::sink();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(INTERRUPTED.to_owned()),
        result = async {
            let (status, _, _) = tokio::try_join!(
                tree.wait(),
                tokio::io::copy(&mut stdout, &mut sink),
                stderr.read_to_end(&mut errors),
            )?;
            Ok::<_, std::io::Error>(status)
        } => result.map_err(|error| error.to_string()),
    };
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            tree.terminate()
                .await
                .map_err(|cleanup| format!("{error}; {cleanup}"))?;
            return Err(error);
        }
    };
    if status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&errors);
    Err(stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map_or_else(|| status.to_string(), |line| line.trim().to_owned()))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Skipped {
    version: String,
}

fn skipped(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join(SKIP_FILE)).ok()?;
    Some(serde_json::from_str::<Skipped>(&text).ok()?.version)
}

pub fn skip(home: &Path, version: &str) -> std::io::Result<()> {
    let text = serde_json::to_string(&Skipped {
        version: version.to_owned(),
    })?;
    let mut file = std::fs::OpenOptions::new();
    file.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    std::fs::create_dir_all(home)?;
    std::io::Write::write_all(&mut file.open(home.join(SKIP_FILE))?, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_only_upgrades_within_itself() {
        assert_eq!(channel("0.1.0-alpha.3"), "alpha");
        assert_eq!(channel("0.5.20-beta.0"), "beta");
        assert_eq!(channel("0.5.21"), "latest");
        assert!(newer("0.1.0-alpha.0", "0.1.0-alpha.1"));
        assert!(newer("0.1.0-alpha.9", "0.2.0-alpha.0"));
        assert!(!newer("0.1.0-alpha.1", "0.1.0-alpha.1"));
        assert!(!newer("0.1.0-alpha.1", "0.1.0-alpha.0"));
        assert!(!newer("0.1.0-alpha.1", "0.1.0-beta.0"));
        assert!(!newer("0.1.0-alpha.1", "0.1.0"));
        assert!(newer("0.5.20", "0.5.21"));
        assert!(!newer("0.5.21", "0.5.21-beta.0"));
        assert_eq!(manual("dimcode", "0.1.0-alpha.0"), "npm i -g dimcode@alpha");
        assert_eq!(manual("dimcode", "0.5.21"), "npm i -g dimcode");
        assert_eq!(
            manual(ALPHA_PACKAGE, "0.1.0-alpha.0"),
            "npm i -g dimcode-alpha@alpha"
        );
    }

    #[test]
    fn a_build_from_source_has_no_channel_to_upgrade_along() {
        assert_eq!(upgrade_tag("0.1.0-alpha.8", false), None);
        assert_eq!(upgrade_tag("0.1.0-alpha.8", true), Some("alpha"));
        assert_eq!(upgrade_tag("0.5.22", true), Some("latest"));
    }

    #[cfg(unix)]
    #[test]
    fn the_install_follows_the_manager_this_copy_came_from() {
        let spec = "0.1.0-alpha.2";
        let npm = installer(
            Path::new("/u/.nvm/versions/node/v24/lib/node_modules/dimcode/node_modules/dimcode-darwin-arm64/bin/dimcode"),
            "dimcode",
            spec,
        )
        .unwrap();
        assert_eq!(
            npm.command_line(),
            "npm install -g --prefer-online --prefix /u/.nvm/versions/node/v24 --globalconfig /u/.nvm/versions/node/v24/etc/npmrc dimcode@0.1.0-alpha.2"
        );
        assert_eq!(npm.package, "dimcode");
        assert_eq!(npm.manager, Manager::Staged);
        let prefix = tempfile::tempdir().unwrap();
        std::fs::create_dir(prefix.path().join("bin")).unwrap();
        std::fs::write(prefix.path().join("bin/npm"), "").unwrap();
        let copied = prefix.path().join("lib/node_modules/dimcode/bin/dimcode");
        let np = installer(&copied, "dimcode", spec).unwrap();
        assert_eq!(np.program, prefix.path().join("bin/npm"));
        assert_eq!(
            np.staging_command(Path::new("/stage"))
                .last()
                .map(String::as_str),
            Some("dimcode@0.1.0-alpha.2")
        );
        let bun = installer(
            Path::new("/u/.bun/install/global/node_modules/dimcode-darwin-arm64/bin/dimcode"),
            "dimcode",
            spec,
        )
        .unwrap();
        assert_eq!(bun.command_line(), "bun add -g dimcode@0.1.0-alpha.2");
        let pnpm = installer(
            Path::new("/u/Library/pnpm/global/5/.pnpm/dimcode-darwin-arm64@0.1.0/node_modules/dimcode-darwin-arm64/bin/dimcode"),
            "dimcode",
            spec,
        )
        .unwrap();
        assert_eq!(pnpm.command_line(), "pnpm add -g dimcode@0.1.0-alpha.2");
        let alpha = installer(
            Path::new("/u/Library/pnpm/global/5/.pnpm/dimcode-darwin-arm64@0.1.0-alpha.2/node_modules/dimcode-darwin-arm64/bin/dimcode"),
            ALPHA_PACKAGE,
            spec,
        )
        .unwrap();
        assert_eq!(
            alpha.command_line(),
            "pnpm add -g dimcode-alpha@0.1.0-alpha.2"
        );
        assert!(installer(Path::new("/u/dim/target/debug/dimcode"), "dimcode", spec).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_install_keeps_the_in_place_command_on_windows() {
        let prefix = tempfile::tempdir().unwrap();
        std::fs::write(prefix.path().join("npm.cmd"), "").unwrap();
        let copied = prefix
            .path()
            .join("node_modules")
            .join("dimcode")
            .join("bin")
            .join("dimcode.exe");
        let install = installer(&copied, "dimcode", "0.1.0-alpha.2").unwrap();
        assert_eq!(install.program, prefix.path().join("npm.cmd"));
        assert!(install.command_line().ends_with("dimcode@0.1.0-alpha.2"));
        assert!(install.command_line().contains("--prefer-online"));
        assert!(matches!(install.manager, Manager::InPlace { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn a_manager_resolves_to_the_program_that_exists_on_path() {
        let executable_only = tempfile::tempdir().unwrap();
        std::fs::write(executable_only.path().join("pnpm.exe"), "").unwrap();
        let both = tempfile::tempdir().unwrap();
        std::fs::write(both.path().join("npm.exe"), "").unwrap();
        std::fs::write(both.path().join("npm.cmd"), "").unwrap();
        let path = |directory: &tempfile::TempDir| std::iter::once(directory.path().to_path_buf());
        assert_eq!(
            manager_program_in("pnpm", path(&executable_only)),
            PathBuf::from("pnpm.exe")
        );
        assert_eq!(
            manager_program_in("npm", path(&both)),
            PathBuf::from("npm.exe")
        );
        let shim_only = tempfile::tempdir().unwrap();
        std::fs::write(shim_only.path().join("npm.cmd"), "").unwrap();
        assert_eq!(
            manager_program_in("npm", path(&shim_only)),
            PathBuf::from("npm.cmd")
        );
        assert_eq!(
            manager_program_in("yarn", path(&shim_only)),
            PathBuf::from("yarn")
        );
    }
}
