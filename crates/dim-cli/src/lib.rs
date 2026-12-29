mod args;
mod client;
mod commands;
mod line_client;
mod locale;
mod media;
mod model;
mod projection;
mod sanitize;
mod session_host;
mod ui;
mod wire;

use args::{Action, Options};
pub(crate) use dim_client::is_verified_local_approval;
use rutis::host::CtxHost;
use std::io::{IsTerminal, Read};
use std::sync::Arc;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;

pub use args::MigrationOperation;

pub struct Prepared(Options);

pub struct MigrationInvocation {
    pub home: std::path::PathBuf,
    pub home_explicit: bool,
    pub json: bool,
    pub channel: &'static str,
    pub themes: Vec<String>,
    pub operation: MigrationOperation,
    pub source: Option<std::path::PathBuf>,
    pub source_stopped: bool,
    options: Options,
}

impl MigrationInvocation {
    pub async fn stop_local_daemon(&self, root: &rutis::Ctx, home: &std::path::Path) -> Result<()> {
        let mut options = self.options.clone();
        options.home = home.to_path_buf();
        let locale = crate::ui::i18n::interface_locale(&options.home);
        let (link, connection) = daemon_link(root, &options, false, locale, &[]).await?;
        if let Some(client) = connection.take() {
            client::shutdown(client).await?;
        }
        link.dispose().await?;
        Ok(())
    }
}

pub struct ImportInvocation {
    pub home: std::path::PathBuf,
    pub themes: Vec<String>,
    pub export: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
}

pub enum CliEntry {
    Done,
    Migration(MigrationInvocation),
    Import(ImportInvocation),
    Run(Prepared),
}

pub fn hold_installation() -> std::result::Result<(), String> {
    commands::update::hold_installation()
}

pub fn hold_client_installation() -> std::result::Result<(), String> {
    commands::update::hold_client_installation().map_err(|error| error.to_string())
}

pub fn themes() -> Vec<String> {
    std::iter::once("system")
        .chain(ui::theme::themes::THEMES.iter().map(|theme| theme.id))
        .map(str::to_owned)
        .collect()
}

pub fn sanitize(text: &str) -> String {
    sanitize::safe(text)
}

pub fn sanitize_line(text: &str) -> String {
    sanitize::safe_line(text)
}

pub fn run_cli() -> i32 {
    match prepare() {
        Ok(CliEntry::Done) => 0,
        Ok(CliEntry::Run(prepared)) => run_prepared(prepared),
        Ok(CliEntry::Migration(_) | CliEntry::Import(_)) => {
            eprintln!("Error: migration and import require the dimcode executable");
            1
        }
        Err(error) => {
            eprintln!("Error: {}", sanitize::safe(&error.to_string()));
            1
        }
    }
}

pub fn run_prepared(prepared: Prepared) -> i32 {
    let options = prepared.0;
    let acp = matches!(
        options.action,
        Action::Acp {
            auth_setup: None,
            ..
        }
    );
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(Into::into)
        .and_then(|runtime| {
            let result = runtime.block_on(run(options));
            if acp {
                runtime.shutdown_background();
            }
            result
        });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Error: {}", crate::sanitize::safe(&error.to_string()));
            1
        }
    }
}

async fn run(options: Options) -> Result<i32> {
    let root = rutis::Ctx::root_with_sink(tokio::runtime::Handle::current(), Arc::new(|_| {}));
    let outcome = act(&root, options).await;
    let closed = root.shutdown().await;
    let code = outcome?;
    closed?;
    Ok(code)
}

async fn daemon_link(
    root: &rutis::Ctx,
    options: &Options,
    start: bool,
    locale: locale::Locale,
    features: &[&'static str],
) -> Result<(rutis::host::FiberView, Arc<commands::plugins::Connection>)> {
    let link = root.plugin(commands::plugins::DaemonLink {
        options: options.clone(),
        start,
        locale,
        features: features.to_vec(),
    });
    (&link).await.map_err(plugin_error)?;
    let connection = root
        .get::<commands::plugins::Connection>()
        .ok_or("DaemonLink provided no connection")?;
    Ok((link, connection))
}

async fn open_tui(
    root: &rutis::Ctx,
    options: &Options,
    initial: Option<ui::Initial>,
    locale: locale::Locale,
) -> Result<i32> {
    let (link, _connection) = match daemon_link(
        root,
        options,
        true,
        locale,
        &[dim_agent_types::SESSION_LAGGED_FEATURE],
    )
    .await
    {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        Err(error) => match error.downcast_ref::<client::NewerStore>() {
            Some(store) => {
                return commands::update::recover_startup(
                    &options.home,
                    &client::invocation(options),
                    store,
                )
                .await;
            }
            None => return Err(error),
        },
        result => result?,
    };
    let env = ui::Env {
        home: options.home.clone(),
        workspace: options.workspace().as_str().to_owned(),
        fullscreen: options
            .fullscreen
            .unwrap_or_else(|| ui::config::saved_fullscreen(&options.home)),
        initial,
        resume: options.resume.clone(),
        program: client::invocation_word(&crate::commands::update::entry_command()),
        invocation: client::invocation(options),
        draft: take_update_draft(&options.home),
    };
    let (leave, mut left) = tokio::sync::oneshot::channel();
    let (update, mut updated) = tokio::sync::oneshot::channel();
    let tui = root.plugin(commands::plugins::Tui {
        env,
        options: options.clone(),
        leave: std::sync::Mutex::new(Some(leave)),
        update: std::sync::Mutex::new(Some(update)),
    });
    (&tui).await.map_err(plugin_error)?;
    let ended: std::result::Result<i32, Box<ui::tui::UpdateRequest>> = tokio::select! {
        biased;
        Ok(request) = &mut updated => Err(Box::new(request)),
        code = &mut left => Ok(code.map_err(|_| "the terminal interface ended without a result")?),
    }
    .and_then(|code| {
        updated
            .try_recv()
            .map_or(Ok(code), |req| Err(Box::new(req)))
    });
    tui.dispose().await?;
    link.dispose().await?;
    match ended {
        Ok(code) => Ok(code),
        Err(request) => {
            let code = update_after_tui(options, locale, *request).await;
            flush_history_for_update();
            code
        }
    }
}

async fn ensure_replacement_daemon(
    options: &Options,
    command: &str,
    stopped: bool,
    launcher: Option<&std::path::Path>,
) {
    if !stopped {
        return;
    }
    let started = match launcher {
        Some(launcher) => client::start_replacement_daemon(options, launcher).await,
        None => Err("the update produced no launcher to start the replacement server".to_owned()),
    };
    if let Err(error) = started {
        eprintln!("Could not start the App Server: {error}. Start it with: {command} daemon start");
    }
}

async fn update_after_tui(
    options: &Options,
    locale: locale::Locale,
    request: ui::tui::UpdateRequest,
) -> Result<i32> {
    let command = client::invocation(options);
    let resume = |code: i32| {
        if let Some(session) = &request.session_id {
            eprintln!(
                "Resume this session with: {command} --resume {}",
                client::shell_word(session)
            );
        }
        Ok(code)
    };
    let mut signals = client::Signals::listen()?;
    let run = commands::update::run_orchestrated(
        options,
        locale,
        commands::update::DEFAULT_DRAIN_TIMEOUT,
        &command,
        &mut signals,
    )
    .await;
    match run.outcome {
        commands::update::OrchestratedOutcome::Updated => {
            if let Some(launcher) = run.restart_launcher {
                match restart(
                    &launcher,
                    &options.home,
                    request.fullscreen,
                    request.session_id.as_deref(),
                    request.draft.as_ref(),
                ) {
                    Ok(code) => Ok(code),
                    Err(error) => {
                        ensure_replacement_daemon(
                            options,
                            &command,
                            run.stopped_daemon,
                            Some(&launcher),
                        )
                        .await;
                        Err(error)
                    }
                }
            } else {
                ensure_replacement_daemon(
                    options,
                    &command,
                    run.stopped_daemon,
                    run.launcher.as_deref(),
                )
                .await;
                eprintln!("Start {command} again to use the new version.");
                resume(0)
            }
        }
        commands::update::OrchestratedOutcome::Cancelled(_) => {
            ensure_replacement_daemon(
                options,
                &command,
                run.stopped_daemon,
                run.launcher.as_deref(),
            )
            .await;
            eprintln!("Update cancelled. To update later, run: {command} update");
            resume(130)
        }
        commands::update::OrchestratedOutcome::FailedStop(error) => {
            ensure_replacement_daemon(
                options,
                &command,
                run.stopped_daemon,
                run.launcher.as_deref(),
            )
            .await;
            eprintln!("Could not update: {error}");
            resume(1)
        }
        commands::update::OrchestratedOutcome::FailedInstall(error) => {
            ensure_replacement_daemon(
                options,
                &command,
                run.stopped_daemon,
                run.launcher.as_deref(),
            )
            .await;
            eprintln!("Error: {error}");
            eprintln!("To try again, run: {command} update");
            resume(1)
        }
    }
}

fn flush_history_for_update() {
    if !ui::composer::history::flush_within(std::time::Duration::from_secs(5)) {
        eprintln!("Input history is still waiting for its lock; the last entry may not be saved.");
    }
}

const UPDATE_DRAFT_ENV: &str = "DIMCODE_UPDATE_DRAFT";

fn unlink_candidate_inside_home(canonical_home: &std::path::Path, path: &std::path::Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    let parent = if parent.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        parent
    };
    let Ok(canonical_parent) = std::fs::canonicalize(parent) else {
        return;
    };
    if canonical_parent.starts_with(canonical_home) {
        let _ = std::fs::remove_file(canonical_parent.join(name));
    }
}

fn take_update_draft_path(
    home: &std::path::Path,
    raw: &std::ffi::OsStr,
) -> Option<ui::update_drafts::UpdateDrafts> {
    let path = std::path::PathBuf::from(raw);
    let home = std::fs::canonicalize(home).ok()?;
    let Ok(canonical) = std::fs::canonicalize(&path) else {
        unlink_candidate_inside_home(&home, &path);
        return None;
    };
    if canonical == home || !canonical.starts_with(&home) {
        unlink_candidate_inside_home(&home, &path);
        return None;
    }
    let content = std::fs::read_to_string(&canonical).ok();
    let _ = std::fs::remove_file(&canonical);
    content.and_then(|text| ui::update_drafts::UpdateDrafts::decode(&text))
}

fn take_update_draft(home: &std::path::Path) -> Option<ui::update_drafts::UpdateDrafts> {
    let raw = std::env::var_os(UPDATE_DRAFT_ENV)?;
    take_update_draft_path(home, &raw)
}

#[cfg(unix)]
fn write_update_draft(
    home: &std::path::Path,
    draft: &ui::update_drafts::UpdateDrafts,
) -> Option<std::path::PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if draft.is_empty() {
        return None;
    }
    let encoded = draft.encode().ok()?;
    let _ = std::fs::create_dir_all(home);
    let path = home.join(format!("update-draft-{}.json", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .ok()?;
    if file.write_all(encoded.as_bytes()).is_err() {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path)
}

#[cfg(unix)]
fn restart(
    launcher: &std::path::Path,
    home: &std::path::Path,
    fullscreen: bool,
    session: Option<&str>,
    draft: Option<&ui::update_drafts::UpdateDrafts>,
) -> Result<i32> {
    use std::os::unix::process::CommandExt;
    flush_history_for_update();
    let mut command = std::process::Command::new(launcher);
    command.args(restart_args(
        std::env::args_os().skip(1),
        fullscreen,
        session,
    ));
    let draft_file = draft.and_then(|drafts| write_update_draft(home, drafts));
    if let Some(path) = &draft_file {
        command.env(UPDATE_DRAFT_ENV, path);
    } else {
        command.env_remove(UPDATE_DRAFT_ENV);
    }
    let error = command.exec();
    if let Some(path) = draft_file {
        let _ = std::fs::remove_file(path);
    }
    Err(format!("Cannot start {}: {error}", launcher.display()).into())
}

#[cfg(not(unix))]
fn restart(
    _: &std::path::Path,
    _: &std::path::Path,
    _: bool,
    _: Option<&str>,
    _: Option<&ui::update_drafts::UpdateDrafts>,
) -> Result<i32> {
    unreachable!("only a staged unix installation names a restart launcher")
}

#[cfg(unix)]
fn restart_args(
    original: impl IntoIterator<Item = std::ffi::OsString>,
    fullscreen: bool,
    session: Option<&str>,
) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    let mut original = original.into_iter();
    while let Some(arg) = original.next() {
        match arg.to_str() {
            Some("--fullscreen" | "--scrollback" | "--worktree") => {}
            Some(
                "--resume" | "--prompt" | "-p" | "--image" | "--worktree-base"
                | "--worktree-branch",
            ) => {
                original.next();
            }
            _ => args.push(arg),
        }
    }
    args.push(
        if fullscreen {
            "--fullscreen"
        } else {
            "--scrollback"
        }
        .into(),
    );
    if let Some(session) = session {
        args.extend(["--resume".into(), session.into()]);
    }
    args
}

async fn hold_web(
    root: &rutis::Ctx,
    options: &Options,
    port: Option<u16>,
    open_browser: bool,
    locale: locale::Locale,
) -> Result<i32> {
    let (_, connection) = daemon_link(root, options, true, locale, &[]).await?;
    if let Some(notice) = connection.take_notice() {
        eprintln!("{}", daemon_notice(locale, &notice));
    }
    let (done, held) = tokio::sync::oneshot::channel();
    let hold = root.plugin(commands::plugins::WebHold {
        port,
        open_browser,
        home: options.home.clone(),
        done: std::sync::Mutex::new(Some(done)),
    });
    (&hold).await.map_err(plugin_error)?;
    held.await
        .map_err(|_| "the Web workspace hold ended without a result")?
}

async fn disable_web(root: &rutis::Ctx, options: &Options, locale: locale::Locale) -> Result<i32> {
    let (link, connection) = daemon_link(root, options, false, locale, &[]).await?;
    let Some(mut client) = connection.take() else {
        println!("Daemon is not running.");
        let _ = link.dispose().await;
        return Ok(0);
    };
    #[derive(serde::Deserialize)]
    struct Status {
        open: bool,
    }
    let status: Status = client.typed("web.disable", serde_json::json!({})).await?;
    println!(
        "{}",
        if status.open {
            "Web switch off; the entry is still held by another client."
        } else {
            "Web switch off."
        }
    );
    let _ = link.dispose().await;
    Ok(0)
}

fn plugin_error(error: Arc<rutis::host::ErrorKind>) -> Error {
    match &*error {
        rutis::host::ErrorKind::PluginFailed(source) => {
            if let Some(store) = source.downcast_ref::<client::NewerStore>() {
                return Box::new(store.clone());
            }
            source.to_string().into()
        }
        other => other.to_string().into(),
    }
}

pub(crate) const DAEMON_BUSY: &str = "The App Server is still {server} because other clients are using it; this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}.";
pub(crate) const DAEMON_BUSY_COUNTS: &str = "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}); this {client} client uses it too. Run `dimcode daemon stop` when they are done, and the next start runs {client}.";
pub(crate) const DAEMON_TOO_OLD: &str = "The App Server is still {server} because other clients are using it, and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}.";
pub(crate) const DAEMON_TOO_OLD_COUNTS: &str = "The App Server is still {server} because other clients are using it (connections: {connections}, attached Sessions: {attached}, running turns: {running}), and it speaks protocol v{protocol}, which this {client} client cannot use. No Session was started. Run `dimcode daemon stop` when they are done, and the next start runs {client}.";
pub(crate) const DAEMON_BUILD_DIFFERENT: &str = "The App Server is still using a different build of {server}. Some features may be unavailable. After active work finishes, exit this client, run `{command}`, then reopen it.";
pub(crate) const DAEMON_BUILD_UNVERIFIED: &str = "The App Server's build could not be verified as this client's. If features are missing after an update, wait for active work to finish, exit this client, run `{command}`, then reopen it.";

pub(crate) const DAEMON_UPGRADING: &str = "Upgrading the local store from format v{from} to v{to}; this can take a while on a large store.";
pub(crate) const DAEMON_UPGRADING_PROGRESS: &str =
    "Upgrading the local store · {seconds} s · {stage}";
const UPGRADE_STAGE_IMAGES: &str = "moving retained images into Session files";
const UPGRADE_STAGE_INDEX: &str = "updating the text index of the rows that changed";
const UPGRADE_STAGE_VERIFY: &str = "checking and committing the upgraded store";
#[cfg(test)]
pub(crate) const UPGRADE_STAGE_LINES: [&str; 3] = [
    UPGRADE_STAGE_IMAGES,
    UPGRADE_STAGE_INDEX,
    UPGRADE_STAGE_VERIFY,
];

pub(crate) fn store_upgrade_line(locale: locale::Locale, upgrade: &client::StoreUpgrade) -> String {
    let from = upgrade.from.to_string();
    let to = upgrade.to.to_string();
    crate::ui::i18n::tf_in(locale, DAEMON_UPGRADING, &[("from", &from), ("to", &to)])
}

pub(crate) fn store_upgrade_progress_line(
    locale: locale::Locale,
    stage: client::UpgradeStage,
    elapsed: std::time::Duration,
) -> String {
    let seconds = elapsed.as_secs().to_string();
    let stage = crate::ui::i18n::t_in(locale, upgrade_stage_line(stage));
    crate::ui::i18n::tf_in(
        locale,
        DAEMON_UPGRADING_PROGRESS,
        &[("seconds", &seconds), ("stage", stage)],
    )
}

fn upgrade_stage_line(stage: client::UpgradeStage) -> &'static str {
    match stage {
        client::UpgradeStage::Images => UPGRADE_STAGE_IMAGES,
        client::UpgradeStage::Index => UPGRADE_STAGE_INDEX,
        client::UpgradeStage::Verify => UPGRADE_STAGE_VERIFY,
    }
}

#[derive(Default)]
pub(crate) struct UpgradeLine {
    drawn: bool,
}
impl UpgradeLine {
    pub(crate) fn write(&mut self, text: &str) {
        let mut stderr = std::io::stderr();
        if !std::io::IsTerminal::is_terminal(&stderr) {
            use std::io::Write;
            let _ = writeln!(stderr, "{text}");
            return;
        }
        let width = crossterm::terminal::size().map_or(80, |(width, _)| width);
        let text = ui::text::truncate_cells(text, width.saturating_sub(1).into());
        let _ = crossterm::execute!(
            stderr,
            crossterm::cursor::MoveToColumn(0),
            crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
            crossterm::style::Print(text),
        );
        self.drawn = true;
    }
    pub(crate) fn finish(&mut self) {
        if self.drawn {
            let mut stderr = std::io::stderr();
            let _ = crossterm::execute!(
                stderr,
                crossterm::cursor::MoveToColumn(0),
                crossterm::terminal::Clear(crossterm::terminal::ClearType::CurrentLine),
            );
            self.drawn = false;
        }
    }
}

pub(crate) fn daemon_notice(locale: locale::Locale, notice: &client::DaemonNotice) -> String {
    let (server, counts) = match notice {
        client::DaemonNotice::Kept { server, counts } => (server, counts),
        client::DaemonNotice::Build {
            server,
            kind,
            command,
        } => {
            let server = sanitize::safe(server);
            let command = sanitize::safe(command);
            return crate::ui::i18n::tf_in(
                locale,
                match kind {
                    client::BuildKind::Different => DAEMON_BUILD_DIFFERENT,
                    client::BuildKind::Unverified => DAEMON_BUILD_UNVERIFIED,
                },
                &[("server", &server), ("command", &command)],
            );
        }
    };
    let server = sanitize::safe(server);
    let client_version = env!("CARGO_PKG_VERSION");
    match counts {
        Some(counts) => {
            let connections = counts.connections.to_string();
            let attached = counts.attached_sessions.to_string();
            let running = counts.running.to_string();
            crate::ui::i18n::tf_in(
                locale,
                DAEMON_BUSY_COUNTS,
                &[
                    ("server", &server),
                    ("client", client_version),
                    ("connections", &connections),
                    ("attached", &attached),
                    ("running", &running),
                ],
            )
        }
        None => crate::ui::i18n::tf_in(
            locale,
            DAEMON_BUSY,
            &[("server", &server), ("client", client_version)],
        ),
    }
}

pub(crate) fn daemon_too_old(
    locale: locale::Locale,
    server: &str,
    counts: Option<client::BusyCounts>,
    protocol: u32,
) -> String {
    let server = sanitize::safe(server);
    let client_version = env!("CARGO_PKG_VERSION");
    let protocol = protocol.to_string();
    match counts {
        Some(counts) => {
            let connections = counts.connections.to_string();
            let attached = counts.attached_sessions.to_string();
            let running = counts.running.to_string();
            crate::ui::i18n::tf_in(
                locale,
                DAEMON_TOO_OLD_COUNTS,
                &[
                    ("server", &server),
                    ("client", client_version),
                    ("protocol", &protocol),
                    ("connections", &connections),
                    ("attached", &attached),
                    ("running", &running),
                ],
            )
        }
        None => crate::ui::i18n::tf_in(
            locale,
            DAEMON_TOO_OLD,
            &[
                ("server", &server),
                ("client", client_version),
                ("protocol", &protocol),
            ],
        ),
    }
}

pub(crate) fn session_create_params(options: &Options) -> serde_json::Value {
    let mut params = serde_json::json!({"cwd": options.workspace().as_str()});
    if let Some(policy) = args::permission::creation_policy(options) {
        params["permissionPolicy"] = policy;
    }
    params
}

pub(crate) fn session_create_from_options(
    client: &client::Client,
    options: &Options,
) -> Result<serde_json::Value> {
    let mut params = session_create_params(options);
    add_creation_tool_mode(client, options, &mut params);
    options.creation_startup(&mut params);
    add_creation_worktree(client, options, &mut params)?;
    if let Some(preferences) = options.creation_preferences() {
        params["modelPreferences"] = preferences;
    }
    Ok(params)
}

const ENVS_UNSUPPORTED: &str =
    "This daemon does not support session execution environments; upgrade it or omit --env";
const E2B_PROVISION_UNSUPPORTED: &str =
    "This daemon does not support server-side E2B session provisioning; upgrade the daemon";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateEnvEntry {
    target: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    owner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provision: Option<&'static str>,
}

pub(crate) fn add_creation_envs(
    client: &client::Client,
    options: &Options,
    params: &mut serde_json::Value,
) -> Result<()> {
    if options.envs.is_empty() {
        return Ok(());
    }
    if !client.offers("session.create.envs") {
        return Err(ENVS_UNSUPPORTED.into());
    }
    let mut specs = Vec::with_capacity(options.envs.len());
    let mut default_env = None;
    for raw in &options.envs {
        if raw == "e2b" {
            if !client.offers("session.env.provision.e2b") {
                return Err(E2B_PROVISION_UNSUPPORTED.into());
            }
            let suffix = uuid::Uuid::new_v4().simple().to_string();
            let target = format!("e2b-{}", &suffix[..8]);
            if default_env.is_none() {
                default_env = Some(target.clone());
            }
            specs.push(serde_json::to_value(CreateEnvEntry {
                target,
                owner: true,
                provision: Some("e2b"),
            })?);
        } else {
            if default_env.is_none() {
                default_env = Some(raw.clone());
            }
            specs.push(serde_json::Value::String(raw.clone()));
        }
    }
    params["envs"] = serde_json::Value::Array(specs);
    if let Some(default_env) = default_env {
        params["defaultEnv"] = serde_json::Value::String(default_env);
    }
    Ok(())
}

const WORKTREE_UNSUPPORTED: &str = "This daemon cannot create a Session in a managed worktree; upgrade it or start the Session without --worktree";

pub(crate) fn add_creation_tool_mode(
    client: &client::Client,
    options: &Options,
    params: &mut serde_json::Value,
) {
    if client.offers("session.create.toolMode")
        && let Some(mode) = crate::client::configure::saved_tool_mode(&options.home)
        && matches!(mode.as_str(), "normal" | "codemode" | "shell")
    {
        params["toolMode"] = serde_json::json!(mode);
    }
}

pub(crate) fn add_creation_worktree(
    client: &client::Client,
    options: &Options,
    params: &mut serde_json::Value,
) -> Result<()> {
    let Some(worktree) = options.creation_worktree() else {
        return Ok(());
    };
    if !client.offers("session.create.worktree") {
        return Err(WORKTREE_UNSUPPORTED.into());
    }
    params["worktree"] = worktree;
    Ok(())
}

pub(crate) async fn model_adoption_error(
    client: &mut client::Client,
    target: Option<(&str, &str)>,
    error: Error,
) -> Error {
    let Some((provider_id, model_id)) = target else {
        return error;
    };
    let Some(hint) = declaration_hint(client, provider_id, model_id).await else {
        return error;
    };
    format!("{error} {hint}").into()
}

async fn declaration_hint(
    client: &mut client::Client,
    provider_id: &str,
    model_id: &str,
) -> Option<String> {
    let snapshot: wire::ProviderCatalogSnapshot = client
        .typed(
            "provider.catalog",
            serde_json::json!({"providerId": provider_id,"modelId":model_id}),
        )
        .await
        .ok()?;
    let undeclared = snapshot.catalog.is_some_and(|catalog| {
        catalog
            .models
            .into_iter()
            .any(|model| model.id == model_id && !model.missing_limits.is_empty())
    });
    undeclared.then(|| {
        crate::ui::i18n::tf(
            "Declare them with dimcode models {provider} --set-limits {model} --context-window N --max-output-tokens N.",
            &[("provider", provider_id), ("model", model_id)],
        )
    })
}

pub(crate) fn limits_undeclared(
    missing_limits: &[String],
    unavailable_reason: Option<&str>,
    disabled: bool,
) -> bool {
    !disabled
        && !missing_limits.is_empty()
        && unavailable_reason.is_none_or(|reason| reason == "limits_undeclared")
}

pub fn prepare() -> Result<CliEntry> {
    let mut options = Options::parse(std::env::args().skip(1))?;
    if matches!(options.action, Action::Help) {
        print!("{}", args::HELP);
        return Ok(CliEntry::Done);
    }
    if matches!(options.action, Action::AcpHelp) {
        print!("{}", args::ACP_HELP);
        return Ok(CliEntry::Done);
    }
    if matches!(options.action, Action::Version) {
        println!("dimcode {}", dim_agent_capabilities::build::current());
        return Ok(CliEntry::Done);
    }
    if let Some((name, index)) = options.named_target.take() {
        let mut native: Vec<_> = std::env::args().skip(1).collect();
        native.drain(index..index + 2);
        let mut args = vec!["connect".into(), name];
        if matches!(options.action, Action::Chat | Action::Tui)
            && !options.cwd_explicit
            && options.resume.is_none()
            && options.prompt.is_none()
            && std::io::stdin().is_terminal()
        {
            args.push("--pick-sessions".into());
        }
        args.push("--".into());
        args.extend(native);
        options.action = Action::Share(args);
    }
    if commands::sharing::proxy().is_some() {
        let local_command = match &options.action {
            Action::DaemonVacuum { .. } => Some("daemon vacuum"),
            Action::DaemonMigrate { .. } => Some("daemon migrate"),
            Action::Timeline { .. } => Some("export (offline Timeline)"),
            Action::Migration(_) => Some("migration"),
            Action::Import(_) => Some("import"),
            Action::Update { .. } => Some("update"),
            Action::WebInstall => Some("web install"),
            Action::Web { off: false, .. } => Some("web"),
            Action::Share(_) => Some("share"),
            Action::DefaultTerminalMode { .. } => Some("setting the default terminal mode"),
            _ => None,
        };
        if let Some(command) = local_command {
            return Err(commands::sharing::unavailable(command).into());
        }
    }
    if matches!(options.action, Action::McpLogin(_)) && !std::io::stdin().is_terminal() {
        return Err(
            "MCP sign-in requires a terminal; run dimcode mcp login ID interactively".into(),
        );
    }
    if matches!(options.action, Action::Tui) && !std::io::stdin().is_terminal() {
        return Err("tui requires an interactive terminal".into());
    }
    if matches!(options.action, Action::Exec)
        && options.prompt.is_none()
        && options.images.is_empty()
        && std::io::stdin().is_terminal()
    {
        return Err("exec requires --prompt TEXT, --image PATH or redirected stdin".into());
    }
    if let Action::DefaultTerminalMode { fullscreen } = options.action {
        if let Some(error) = ui::config::save_fullscreen(&options.home, fullscreen) {
            return Err(error.into());
        }
        let mode = if fullscreen {
            "fullscreen"
        } else {
            "scrollback"
        };
        println!("Default terminal mode: {mode}");
        return Ok(CliEntry::Done);
    }
    if matches!(options.action, Action::Chat | Action::Exec)
        && options.prompt.is_none()
        && !std::io::stdin().is_terminal()
    {
        let mut prompt = String::new();
        std::io::stdin()
            .take(16 * 1024 * 1024 + 1)
            .read_to_string(&mut prompt)?;
        if prompt.len() > 16 * 1024 * 1024 {
            return Err("stdin prompt exceeds 16 MiB".into());
        }
        if prompt.trim().is_empty() && options.images.is_empty() {
            return Err("Provide --prompt TEXT, piped stdin, or an interactive terminal".into());
        }
        if !prompt.is_empty() {
            options.prompt = Some(prompt);
        }
    }
    options.resolve_workspace()?;
    match options.action.clone() {
        Action::Migration(command) => Ok(CliEntry::Migration(MigrationInvocation {
            home: options.home.clone(),
            home_explicit: options.home_explicit,
            json: options.json,
            channel: commands::update::channel(env!("CARGO_PKG_VERSION")),
            themes: themes(),
            operation: command.operation,
            source: command.source,
            source_stopped: command.source_stopped,
            options,
        })),
        Action::Import(command) => Ok(CliEntry::Import(ImportInvocation {
            home: options.home,
            themes: themes(),
            export: command.export,
            cwd: command.cwd,
        })),
        _ => Ok(CliEntry::Run(Prepared(options))),
    }
}

async fn run_acp(
    root: &rutis::Ctx,
    options: &Options,
    agent_id: Option<String>,
    protocols: dim_acp::Protocols,
    locale: locale::Locale,
) -> Result<i32> {
    let mut signals = client::Signals::listen()?;
    let linked =
        client::connect_inner_with_features(options, true, locale, protocols.native_features())
            .await?
            .ok_or("App Server did not start")?;
    if let Some(notice) = &linked.notice {
        eprintln!("{}", daemon_notice(locale, notice));
    }
    let client = linked.client;
    let (gateway, finished) = dim_acp::AcpGateway::new(
        client,
        dim_acp::Io {
            reader: Box::new(tokio::io::stdin()),
            writer: Box::new(tokio::io::stdout()),
        },
        agent_id,
        dim_agent_capabilities::build::current(),
    );
    let directory = options
        .directory
        .clone()
        .unwrap_or_else(|| commands::login::account_directory().into());
    let mut terminal_args = vec![
        "acp".into(),
        "--redirect-uri".into(),
        options.redirect_uri.clone(),
    ];
    for (flag, path) in [
        ("--home", Some(&options.home)),
        ("--server", options.server.as_ref()),
        ("--model-config", options.model_config.as_ref()),
    ] {
        if let Some(path) = path {
            terminal_args.extend([
                flag.into(),
                std::path::absolute(path)?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "ACP terminal authentication requires UTF-8 paths")?,
            ]);
        }
    }
    terminal_args.extend(["--directory".into(), directory.clone()]);
    let gateway = gateway.protocols(protocols).login(dim_acp::auth::Login {
        directory,
        redirect_uri: options.redirect_uri.clone(),
        open_browser: if std::env::var("DIMCODE_OAUTH_MANUAL").is_ok_and(|value| value == "1") {
            None
        } else {
            Some(commands::browser::open)
        },
        terminal_args: Some(terminal_args),
    });
    let gateway = root.plugin(gateway);
    (&gateway).await.map_err(plugin_error)?;
    let (code, result) = tokio::select! {
        result = finished => (0, result.map_err(|_| "ACP gateway ended without a result")?),
        () = signals.received() => (130, Ok(())),
    };
    gateway.dispose().await?;
    result?;
    Ok(code)
}

async fn act(root: &rutis::Ctx, mut options: Options) -> Result<i32> {
    if let Action::Update {
        drain_timeout,
        no_wait,
    } = options.action
    {
        let locale = crate::ui::i18n::interface_locale(&options.home);
        let mut signals = client::Signals::listen()?;
        let command = client::invocation(&options);
        let timeout = if no_wait {
            std::time::Duration::ZERO
        } else {
            drain_timeout.unwrap_or(commands::update::DEFAULT_DRAIN_TIMEOUT)
        };
        let run =
            commands::update::run_orchestrated(&options, locale, timeout, &command, &mut signals)
                .await;
        ensure_replacement_daemon(
            &options,
            &command,
            run.stopped_daemon,
            run.launcher.as_deref(),
        )
        .await;
        return match run.outcome {
            commands::update::OrchestratedOutcome::Updated => Ok(0),
            commands::update::OrchestratedOutcome::Cancelled(error)
            | commands::update::OrchestratedOutcome::FailedStop(error)
            | commands::update::OrchestratedOutcome::FailedInstall(error) => Err(error),
        };
    }
    commands::update::hold_client_installation()?;
    let locale = crate::ui::i18n::interface_locale(&options.home);
    crate::ui::i18n::set(locale);
    if let Action::Share(arguments) = &options.action {
        if arguments.first().is_some_and(|arg| arg == "account") {
            return commands::sharing::account::run(&options, locale, &arguments[1..]).await;
        }
        if matches!(
            arguments.first().map(String::as_str),
            Some("enable" | "reset" | "rename" | "method")
        ) {
            let mut local = options.clone();
            local.action = Action::Chat;
            if client::connect_local(&local, false, locale)
                .await?
                .is_none()
            {
                client::connect_local(&local, true, locale).await?;
            }
        }
        return commands::sharing::run(&options.home, arguments);
    }
    if let Action::Acp {
        auth_setup: Some(method),
        ..
    } = &options.action
    {
        let linked = client::connect_inner(&options, true, locale)
            .await?
            .ok_or("App Server did not start")?;
        if let Some(notice) = &linked.notice {
            eprintln!("{}", daemon_notice(locale, notice));
        }
        let mut client = linked.client;
        let (provider, device) = dim_acp::auth::terminal_method(&mut client, method).await?;
        options.device = device;
        return commands::login::login(&mut client, &options, Some(&provider)).await;
    }
    if let Action::Acp {
        agent_id,
        protocols,
        ..
    } = &options.action
    {
        return run_acp(
            root,
            &options,
            agent_id.clone(),
            protocols.unwrap_or_default(),
            locale,
        )
        .await;
    }
    let starts_tui = match options.action {
        Action::Tui => true,
        Action::Chat => options.prompt.is_none(),
        _ => false,
    };
    if starts_tui && !options.no_tui && ui::tui::is_interactive() {
        if options.permission.is_none() {
            options.permission = ui::config::saved_permission(&options.home)
                .and_then(|preset| args::permission::parse_preset(&preset).ok());
        }
        let initial = match (&options.action, &options.prompt) {
            (Action::Tui, Some(text)) => Some(ui::Initial {
                text: text.clone(),
                images: media::images::load(&options.images)?.images,
            }),
            _ => None,
        };
        return open_tui(root, &options, initial, locale).await;
    }
    if matches!(options.action, Action::WebInstall) {
        if !dim_agent_capabilities::build::release() {
            return Err("A build from source has no published Web workspace; set DIMCODE_WEB_ASSETS to a frontend built from this source, or build the App Server with the embedded-web feature".into());
        }
        let executable = crate::commands::update::launch_exe().unwrap_or_default();
        let assets = client::web_assets(&executable, &options.home);
        return commands::web_install::install(
            &options.home,
            dim_agent_capabilities::build::VERSION,
            &commands::update::registry(),
            assets,
            &mut std::io::stdout(),
        )
        .await;
    }
    if let Action::Web {
        port,
        open_browser,
        off,
    } = options.action
    {
        if off {
            return disable_web(root, &options, locale).await;
        }
        return hold_web(root, &options, port, open_browser, locale).await;
    }

    if let Action::Timeline {
        session_id,
        output,
        database,
    } = &options.action
    {
        commands::export::timeline(&options, session_id, output.as_deref(), database.as_deref())
            .await?;
        return Ok(0);
    }
    if let Action::DaemonVacuum { database } = &options.action {
        commands::maintenance::vacuum(&options, database.as_deref(), locale).await?;
        return Ok(0);
    }
    if let Action::DaemonMigrate { database } = &options.action {
        commands::maintenance::migrate(&options, database.as_deref(), locale).await?;
        return Ok(0);
    }
    if let Action::Plugin { method, params } = &options.action
        && commands::plugin::is_offline(method)
    {
        return commands::plugin::run_offline(method, params, options.json);
    }
    let images = media::images::load(&options.images)?;
    let stop = matches!(options.action, Action::DaemonStop);
    let start = matches!(options.action, Action::DaemonStart);
    let (_, connection) = daemon_link(root, &options, !stop, locale, &[]).await?;
    if stop {
        return client::stop(connection.take()).await;
    }
    if start {
        println!("Daemon is running.");
        return Ok(0);
    }
    if let Some(notice) = connection.take_notice() {
        eprintln!("{}", daemon_notice(locale, &notice));
    }
    let mut client = connection.take().ok_or("App Server did not start")?;
    match &options.action {
        Action::Export {
            session_id,
            format,
            output,
        } => {
            commands::export::write(&mut client, session_id, *format, output.as_deref()).await?;
            if let Some(path) = output {
                eprintln!(
                    "Exported {}: {}",
                    format.label(),
                    sanitize::safe(&path.display().to_string())
                );
            }
            Ok(0)
        }
        Action::SessionRename {
            session_id,
            title,
            clear,
        } => {
            let title = if *clear { None } else { title.as_deref() };
            commands::session::rename(&mut client, session_id, title).await?;
            Ok(0)
        }
        Action::SessionDelete { session_id } => {
            commands::session::delete(&mut client, session_id).await?;
            Ok(0)
        }
        Action::SessionCleanup {
            older_than,
            keep,
            yes,
        } => commands::session::cleanup(&mut client, *older_than, *keep, *yes).await,
        Action::Login(provider) => {
            commands::login::login(&mut client, &options, provider.as_deref()).await
        }
        Action::Account(provider) => commands::login::account(&mut client, provider).await,
        Action::Logout(provider) => commands::login::logout(&mut client, provider).await,
        Action::Models(provider) => {
            if let Some(model) = &options.clear_preferences {
                session_host::clear_saved_model_preferences(&mut client, provider, model).await?;
                println!("{}", crate::ui::i18n::t("Saved model preferences cleared"));
                return Ok(0);
            }
            if options.set_limits.is_some() || options.set_missing_limits {
                let (Some(context_window), Some(max_output_tokens)) =
                    (options.context_window, options.max_output_tokens)
                else {
                    return Err(
                        "--set-limits and --set-missing-limits require --context-window and --max-output-tokens"
                            .into(),
                    );
                };
                let target = match &options.set_limits {
                    Some(model) => session_host::LimitTarget::Model(model.clone()),
                    None => session_host::LimitTarget::Missing,
                };
                session_host::declare_model_limits(
                    &mut client,
                    provider,
                    target,
                    context_window,
                    max_output_tokens,
                )
                .await?;
            }
            let mut params = serde_json::json!({"providerId":provider});
            if let Some(model) = &options.set_limits {
                params["modelId"] = serde_json::json!(model);
            }
            let catalog = if options.refresh {
                Some(
                    client
                        .typed::<wire::ProviderCatalog>("provider.refresh", params)
                        .await?,
                )
            } else {
                client
                    .typed::<wire::ProviderCatalogSnapshot>("provider.catalog", params)
                    .await?
                    .catalog
            };
            if let Some(catalog) = catalog {
                if catalog.models.is_empty() {
                    let notice = if options.refresh {
                        crate::ui::i18n::t("No models. The provider listed none.").to_owned()
                    } else {
                        crate::ui::i18n::tf(
                            "No models. Run dimcode models {id} --refresh to list them.",
                            &[("id", provider)],
                        )
                    };
                    eprintln!("{notice}");
                }
                let mut undeclared = 0;
                for model in catalog.models {
                    let disabled = catalog.disabled_model_ids.contains(&model.id);
                    let limits_only = limits_undeclared(
                        &model.missing_limits,
                        model.unavailable_reason.as_deref(),
                        disabled,
                    );
                    if limits_only {
                        undeclared += 1;
                    }
                    let availability = if disabled {
                        "disabled"
                    } else if limits_only {
                        "undeclared"
                    } else if model.unavailable_reason.is_some() {
                        "unavailable"
                    } else {
                        "available"
                    };
                    println!(
                        "{}\t{}\t{availability}",
                        crate::sanitize::safe(&model.id).replace(['\n', '\t'], " "),
                        crate::sanitize::safe(&model.name).replace(['\n', '\t'], " "),
                    );
                }
                if undeclared > 0 {
                    eprintln!(
                        "{}",
                        crate::ui::i18n::tf(
                            "A model whose limits are undeclared cannot be selected; declare them with dimcode models {id} --set-missing-limits --context-window N --max-output-tokens N.",
                            &[("id", provider)],
                        )
                    );
                }
            } else {
                eprintln!(
                    "{}",
                    crate::ui::i18n::t(
                        "No cached catalog. Sign in and run models PROVIDER --refresh."
                    )
                );
            }
            Ok(0)
        }
        Action::Plugin { method, params } => {
            let mut params = params.clone();
            if options.json
                && let Some(obj) = params.as_object_mut()
            {
                obj.insert("__json".into(), serde_json::Value::Bool(true));
            }
            commands::plugin::run(&mut client, method, params).await
        }
        Action::Modality(command) => {
            let mut stdout = std::io::stdout();
            let mut stderr = std::io::stderr();
            let progress = stderr.is_terminal();
            let mut output = commands::modality::task::Output {
                out: &mut stdout,
                err: &mut stderr,
                json: options.json,
                progress,
            };
            commands::modality::run(&mut client, &options, command, &mut output).await
        }
        Action::RuntimeList => {
            runtime_list(&mut client).await?;
            Ok(0)
        }
        Action::RuntimeInstall(name) => {
            let status: serde_json::Value = client
                .typed("runtime.install", serde_json::json!({ "name": name }))
                .await?;
            println!("{}", runtime_line(&status));
            Ok(0)
        }
        Action::RuntimeConfig { name, source, auto } => {
            let mut params = serde_json::json!({ "name": name });
            if let Some(source) = source {
                params["source"] = serde_json::json!(source);
            }
            if let Some(auto) = auto {
                params["auto"] = serde_json::json!(auto);
            }
            let status: serde_json::Value = client.typed("runtime.configure", params).await?;
            println!("{}", runtime_line(&status));
            Ok(0)
        }
        Action::McpList => {
            commands::mcp::list(&mut client, options.workspace().as_str()).await?;
            Ok(0)
        }
        Action::McpLogin(id) => {
            let mut input = line_client::input::Input::new()?;
            commands::mcp::sign_in(
                &mut client,
                options.workspace().as_str(),
                &mut input,
                id,
                options.mcp_source.as_deref(),
                options.no_browser,
                options.client_secret,
            )
            .await
        }
        Action::McpLogout(id) => {
            commands::mcp::sign_out(
                &mut client,
                options.workspace().as_str(),
                id,
                options.mcp_source.as_deref(),
            )
            .await
        }
        Action::McpDisconnect(id) => {
            commands::mcp::disconnect(
                &mut client,
                options.workspace().as_str(),
                id,
                options.mcp_source.as_deref(),
            )
            .await
        }
        Action::McpEnable { id, enabled } => {
            let state = commands::management::mcp::set_enabled(
                &mut client,
                options.workspace().as_str(),
                id,
                options.mcp_source.as_deref(),
                *enabled,
            )
            .await?;
            commands::mcp::print_report(vec![state.sentence()], state.notes);
            Ok(0)
        }
        Action::McpImport(import) => {
            commands::management::command::import(&mut client, &options, import).await
        }
        Action::Management(request) => {
            commands::management::command::run(&mut client, &options, request).await
        }
        Action::Prompt(command) => {
            commands::prompt::run(&mut client, &options, command.clone()).await
        }
        Action::Settings(command) => {
            commands::settings::run(&mut client, &options, command.clone()).await
        }
        Action::Env(command) => commands::env::run(&mut client, &options, command.clone()).await,
        Action::ManagementEdit { area, id } => {
            commands::management::command::edit(&mut client, &options, area.clone(), id.clone())
                .await
        }
        Action::ManagementSet { area, id, path } => {
            commands::management::command::set(
                &mut client,
                &options,
                area.clone(),
                id.clone(),
                path,
            )
            .await
        }
        Action::ManagementAdd { area, path } => {
            commands::management::command::add(&mut client, &options, area.clone(), path).await
        }
        Action::ManagementStart { area, id, path } => {
            commands::management::command::start(
                &mut client,
                &options,
                area.clone(),
                id.clone(),
                path.as_deref(),
            )
            .await
        }
        Action::WorkflowControl { run_id, action } => {
            commands::management::command::control(&mut client, run_id, action).await
        }
        Action::Recording { enabled } => {
            commands::recording::run(&mut client, &options, *enabled).await
        }
        Action::Realtime { operation } => {
            commands::realtime::run(
                &mut client,
                &options,
                operation.as_deref().unwrap_or("voice"),
            )
            .await
        }
        Action::Chat | Action::Tui | Action::Exec => {
            let blocks = images.images.iter().map(|image| image.block()).collect();
            line_client::session::chat(&mut client, &options, blocks, images.notes).await
        }
        Action::Worktree(command) => {
            commands::worktree::run(&mut client, command, options.json).await
        }
        Action::Acp { .. }
        | Action::Share(_)
        | Action::Migration(_)
        | Action::Import(_)
        | Action::Help
        | Action::AcpHelp
        | Action::Version
        | Action::Update { .. }
        | Action::DaemonStart
        | Action::DaemonStop
        | Action::DaemonVacuum { .. }
        | Action::DaemonMigrate { .. }
        | Action::Timeline { .. }
        | Action::Web { .. }
        | Action::WebInstall
        | Action::DefaultTerminalMode { .. } => unreachable!(),
    }
}

fn runtime_line(status: &serde_json::Value) -> String {
    let auto = status["auto"]
        .as_bool()
        .map(|on| if on { "on" } else { "off" });
    ["name", "source"]
        .iter()
        .filter_map(|field| status[field].as_str())
        .chain(auto)
        .chain(
            ["version", "status", "reason"]
                .iter()
                .filter_map(|field| status[field].as_str()),
        )
        .map(|value| crate::sanitize::safe(value).replace(['\n', '\t'], " "))
        .collect::<Vec<_>>()
        .join("\t")
}

async fn runtime_list(client: &mut client::Client) -> Result<()> {
    let list: Vec<serde_json::Value> = client.typed("runtime.list", serde_json::json!({})).await?;
    for status in &list {
        println!("{}", runtime_line(status));
    }
    Ok(())
}

#[cfg(test)]
mod upgrade_line_tests {
    use super::{UpgradeLine, store_upgrade_progress_line};
    use crate::{client::UpgradeStage, locale::Locale};

    #[test]
    fn a_progress_line_is_one_line_when_nothing_can_be_rewritten() {
        let mut line = UpgradeLine::default();
        line.write("first");
        line.write("second");
        assert!(
            !line.drawn,
            "a stream that cannot be rewritten keeps no line to redraw"
        );
        line.finish();
        assert!(!line.drawn);
    }

    #[test]
    fn the_progress_line_names_the_time_and_the_stage() {
        let english = store_upgrade_progress_line(
            Locale::En,
            UpgradeStage::Index,
            std::time::Duration::from_secs(72),
        );
        assert!(english.contains("72"), "{english}");
        assert!(english.contains("text index"), "{english}");
        let chinese = store_upgrade_progress_line(
            Locale::ZhCn,
            UpgradeStage::Index,
            std::time::Duration::from_secs(72),
        );
        assert!(chinese.contains("72"), "{chinese}");
        assert!(chinese.contains("文本索引"), "{chinese}");
        for stage in [
            UpgradeStage::Images,
            UpgradeStage::Index,
            UpgradeStage::Verify,
        ] {
            let line = store_upgrade_progress_line(Locale::En, stage, Default::default());
            assert!(!line.contains('{'), "{line}");
        }
    }
}

#[cfg(test)]
mod update_draft_tests {
    use super::take_update_draft_path;
    #[cfg(unix)]
    use super::write_update_draft;
    use crate::ui::update_drafts::{DraftSnapshot, UpdateDrafts};

    #[test]
    fn consumes_valid_draft_inside_home_and_unlinks_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let draft = home.join("update-draft.txt");
        std::fs::write(&draft, "hello draft").unwrap();
        assert_eq!(
            take_update_draft_path(&home, draft.as_os_str()),
            Some(UpdateDrafts::from_plain_text("hello draft".into()))
        );
        assert!(!draft.exists());
    }

    #[test]
    fn round_trips_structured_update_drafts_and_falls_back_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        #[cfg(unix)]
        {
            let mut drafts = UpdateDrafts::from_plain_text("active composer".into());
            drafts.palette_stash = Some(DraftSnapshot::plain_text("stashed".into()));
            drafts.unsent_send_now = vec![DraftSnapshot::plain_text("queued send-now".into())];
            let path = write_update_draft(&home, &drafts).expect("draft file written");
            assert_eq!(
                take_update_draft_path(&home, path.as_os_str()),
                Some(drafts)
            );
            assert!(!path.exists());
            assert_eq!(write_update_draft(&home, &UpdateDrafts::default()), None);
        }

        let unknown_version = home.join("future-version.json");
        std::fs::write(
            &unknown_version,
            r#"{"kind":"dimcode.updateDrafts","version":99,"drafts":{}}"#,
        )
        .unwrap();
        assert_eq!(
            take_update_draft_path(&home, unknown_version.as_os_str()),
            None
        );
        assert!(!unknown_version.exists());

        let non_envelope_json = home.join("plain-json.txt");
        std::fs::write(&non_envelope_json, r#"{"kind":"other","text":"keep"}"#).unwrap();
        assert_eq!(
            take_update_draft_path(&home, non_envelope_json.as_os_str()),
            Some(UpdateDrafts::from_plain_text(
                r#"{"kind":"other","text":"keep"}"#.into()
            ))
        );
        assert!(!non_envelope_json.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unlinks_escaped_or_dangling_symlinks_in_home_without_deleting_outside_files() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let outside_dir = dir.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let outside = outside_dir.join("secret.txt");
        std::fs::write(&outside, "keep me").unwrap();

        let escaped = home.join("escaped-draft.txt");
        symlink(&outside, &escaped).unwrap();
        assert_eq!(take_update_draft_path(&home, escaped.as_os_str()), None);
        assert!(escaped.symlink_metadata().is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me");

        let dangling = home.join("dangling-draft.txt");
        symlink(outside_dir.join("missing.txt"), &dangling).unwrap();
        assert_eq!(take_update_draft_path(&home, dangling.as_os_str()), None);
        assert!(dangling.symlink_metadata().is_err());

        assert_eq!(take_update_draft_path(&home, outside.as_os_str()), None);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me");
    }
}
