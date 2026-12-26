use crate::{Migration, MigrationPlugin, Outcome, TaskStatus};
use rutis::host::CtxHost;
use serde_json::{Map, Value, json};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub type CliError = Box<dyn std::error::Error + Send + Sync>;
pub type CliResult<T> = std::result::Result<T, CliError>;

#[derive(Clone, Debug)]
pub enum Operation {
    Inspect,
    Run,
    Retry(String),
    List,
    Show(String),
    Cancel(String),
}

#[derive(Clone, Debug)]
pub struct MigrationCommand {
    pub home: PathBuf,
    pub home_explicit: bool,
    pub json: bool,
    pub channel: &'static str,
    pub themes: Vec<String>,
    pub operation: Operation,
    pub source: Option<PathBuf>,
    pub source_stopped: bool,
}

#[derive(Clone, Debug)]
pub struct ImportCommand {
    pub home: PathBuf,
    pub themes: Vec<String>,
    pub export: PathBuf,
    pub cwd: PathBuf,
}

const USAGE: &str = "Use migration [run|inspect] [--source OLD_HOME], migration retry TASK [--source OLD_HOME], or migration list|show TASK|cancel TASK; scripts must pass --source-stopped";
const MAIN_DISTRIBUTIONS: &[(&str, &str, &str, &str)] = &[
    ("global", ".dim", ".dim", "dimglobal.sqlite"),
    ("cn", ".dimcode", ".dimcode", "dimcode.sqlite"),
];

pub async fn run_import(
    command: ImportCommand,
    sanitize_line: fn(&str) -> String,
) -> CliResult<i32> {
    if !command.cwd.is_absolute() || !command.cwd.is_dir() {
        return Err("The workspace must be an absolute path to an existing directory".into());
    }
    let cwd = command.cwd.canonicalize()?;
    let cwd = cwd
        .to_str()
        .ok_or("The workspace path must be valid UTF-8")?;
    let export = std::fs::read_to_string(&command.export)?;
    let transcripts = dim_import_openwebui::parse_export(&export, cwd)
        .map_err(|error| sanitize_line(&error.to_string()))?;
    let outcomes = run_in_root(async |root| {
        with_migration(root, &command.home, command.themes, async |service| {
            Ok(service.import_transcripts(transcripts).await?)
        })
        .await
    })
    .await?;
    let mut code = 0;
    for (id, outcome) in outcomes {
        if !matches!(outcome, Outcome::Imported | Outcome::AlreadyImported) {
            code = 2;
        }
        println!("{}\t{outcome:?}", sanitize_line(&id));
    }
    Ok(code)
}

pub async fn run_migration(
    command: MigrationCommand,
    stop_daemon: impl AsyncFn(&rutis::Ctx, &Path) -> CliResult<()>,
    sanitize: fn(&str) -> String,
) -> CliResult<i32> {
    if command.channel == "nightly" && !command.home_explicit {
        return Err("Nightly migration requires --home TARGET".into());
    }
    let terminal = crate::terminal::Terminal::new(command.json);
    let json_output = !terminal.is_interactive()
        || !matches!(command.operation, Operation::Run | Operation::Retry(_));
    if matches!(
        command.operation,
        Operation::Inspect | Operation::Run | Operation::Retry(_)
    ) && !command.source_stopped
        && !std::io::stdin().is_terminal()
    {
        return Err(
            "Exit legacy CLI and Desktop using the source home, then pass --source-stopped".into(),
        );
    }
    if matches!(
        command.operation,
        Operation::List | Operation::Show(_) | Operation::Cancel(_)
    ) && (command.source.is_some() || command.source_stopped)
    {
        return Err(USAGE.into());
    }
    let importing = matches!(command.operation, Operation::Run | Operation::Inspect);
    let alpha = command.channel == "alpha";
    let user_home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .ok_or("Cannot locate the distribution homes; pass --home TARGET");
    if command.home_explicit || importing && command.source.is_some() {
        let mut command = command;
        if !command.home_explicit
            && let Some(source) = &command.source
        {
            if source.file_name() != Some(std::ffi::OsStr::new("v2")) {
                return Err("A custom source without a v2 directory requires --home TARGET".into());
            }
            command.home = if alpha {
                user_home?.join(".dimcode-alpha")
            } else {
                let source = std::env::current_dir()?.join(source);
                std::fs::canonicalize(source.parent().ok_or(USAGE)?)?
            };
        }
        let (code, output) = run_in_root(async |root| {
            run_home(root, &command, &terminal, &stop_daemon, sanitize).await
        })
        .await?;
        if let Some(output) = output {
            if json_output {
                println!("{}", serde_json::to_string_pretty(&output)?);
            }
        } else if code == 0 {
            return Err("Migration task was not found in the selected home".into());
        }
        return Ok(code);
    }
    let user_home = user_home?;
    let distributions: &[_] = if alpha {
        &[("cn", ".dimcode", ".dimcode-alpha", "dimcode.sqlite")]
    } else {
        MAIN_DISTRIBUTIONS
    };
    let homes: Vec<_> = distributions
        .iter()
        .filter_map(|&(name, source_directory, target_directory, database)| {
            let home = user_home.join(target_directory);
            let source = user_home.join(source_directory).join("v2");
            let present = if importing {
                source.join(database).is_file()
            } else {
                home.is_dir()
            };
            present.then_some((name, source, home))
        })
        .collect();
    if importing && homes.is_empty() {
        return Err(
            "No default legacy v2 database found; pass --source OLD_HOME for a custom location"
                .into(),
        );
    }
    if importing
        && !command.source_stopped
        && !confirm_sources(
            homes
                .iter()
                .map(|(_, source, home)| (source.as_path(), home.as_path())),
            sanitize,
        )?
    {
        return Ok(130);
    }
    let mut results = Map::new();
    let mut code = 0;
    for (name, source, home) in homes {
        let mut command = command.clone();
        command.home = home.clone();
        if importing {
            command.source = Some(source);
            command.source_stopped = true;
        }
        let outcome = run_in_root(async |root| {
            run_home(root, &command, &terminal, &stop_daemon, sanitize).await
        })
        .await;
        match outcome {
            Ok((status, output)) => {
                if let Some(output) = output {
                    results.insert(name.into(), json!({"home":home,"result":output}));
                }
                if status == 130 {
                    code = 130;
                    break;
                }
                if status == 1 || code == 0 {
                    code = status;
                }
            }
            Err(error) => {
                let cancelled = matches!(
                    error.downcast_ref::<crate::Error>(),
                    Some(crate::Error::Cancelled)
                );
                if !json_output {
                    terminal.error(&home, &error.to_string())?;
                }
                results.insert(name.into(), json!({"home":home,"error":error.to_string()}));
                code = if cancelled { 130 } else { 1 };
                if cancelled {
                    break;
                }
            }
        }
    }
    if results.is_empty() && code == 130 {
        return Ok(code);
    }
    if results.is_empty() && !matches!(command.operation, Operation::List) {
        return Err(
            "Migration task was not found in the distribution homes; use --home for a custom target"
                .into(),
        );
    }
    if json_output {
        println!("{}", serde_json::to_string_pretty(&results)?);
    }
    Ok(code)
}

async fn run_in_root<T>(run: impl AsyncFnOnce(&rutis::Ctx) -> CliResult<T>) -> CliResult<T> {
    let invocation = rutis::Ctx::root()?;
    let outcome = run(&invocation).await;
    let closed = invocation.shutdown().await;
    match closed {
        Ok(()) => outcome,
        Err(error) => Err(error.into()),
    }
}

async fn run_home(
    root: &rutis::Ctx,
    command: &MigrationCommand,
    terminal: &crate::terminal::Terminal,
    stop_daemon: &(impl AsyncFn(&rutis::Ctx, &Path) -> CliResult<()> + ?Sized),
    sanitize: fn(&str) -> String,
) -> CliResult<(i32, Option<Value>)> {
    let mut command = command.clone();
    if matches!(command.operation, Operation::Inspect | Operation::Run) {
        let source = command
            .source
            .take()
            .unwrap_or_else(|| command.home.join("v2"));
        let source = crate::validate_source_home(&source, &command.home)?;
        if !command.source_stopped
            && !confirm_sources([(source.as_path(), command.home.as_path())], sanitize)?
        {
            return Ok((130, None));
        }
        command.source = Some(source);
        command.source_stopped = true;
    }
    with_migration(
        root,
        &command.home,
        command.themes.clone(),
        async |service| {
            let task = match &command.operation {
                Operation::Show(id) | Operation::Retry(id) | Operation::Cancel(id) => Some(id),
                _ => None,
            };
            if let Some(id) = task
                && !service.list().await?.iter().any(|task| &task.id == id)
            {
                return Ok((0, None));
            }
            execute(root, service, &command, terminal, stop_daemon, sanitize).await
        },
    )
    .await
}

pub async fn with_migration<T>(
    root: &rutis::Ctx,
    home: &Path,
    themes: Vec<String>,
    run: impl AsyncFnOnce(&Arc<Migration>) -> CliResult<T>,
) -> CliResult<T> {
    std::fs::create_dir_all(home)?;
    let plugin = root.plugin(MigrationPlugin::new(
        home.to_path_buf(),
        PathBuf::from("rust"),
        themes,
    ));
    (&plugin).await.map_err(plugin_error)?;
    let service = root
        .get::<Migration>()
        .ok_or("Migration plugin provided no service")?;
    let result = run(&service).await;
    plugin.dispose().await?;
    result
}

fn plugin_error(error: Arc<rutis::host::ErrorKind>) -> CliError {
    match &*error {
        rutis::host::ErrorKind::PluginFailed(source) => source.to_string().into(),
        other => other.to_string().into(),
    }
}

fn confirm_sources<'a>(
    sources: impl IntoIterator<Item = (&'a Path, &'a Path)>,
    sanitize: fn(&str) -> String,
) -> CliResult<bool> {
    for (source, target) in sources {
        eprintln!("Source: {}", sanitize(&source.to_string_lossy()));
        eprintln!("Target: {}", sanitize(&target.to_string_lossy()));
    }
    eprint!("Close legacy and native clients using these homes. Continue? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

async fn execute(
    root: &rutis::Ctx,
    service: &Arc<Migration>,
    command: &MigrationCommand,
    terminal: &crate::terminal::Terminal,
    stop_daemon: &(impl AsyncFn(&rutis::Ctx, &Path) -> CliResult<()> + ?Sized),
    sanitize: fn(&str) -> String,
) -> CliResult<(i32, Option<Value>)> {
    match &command.operation {
        Operation::List => Ok((0, Some(serde_json::to_value(service.list().await?)?))),
        Operation::Show(id) => Ok((0, Some(serde_json::to_value(service.report(id).await?)?))),
        Operation::Cancel(id) => Ok((0, Some(serde_json::to_value(service.cancel(id).await?)?))),
        Operation::Inspect => {
            let source = std::fs::canonicalize(command.source.as_ref().ok_or(USAGE)?)?;
            Ok((
                0,
                Some(serde_json::to_value(service.inspect(source, true).await?)?),
            ))
        }
        Operation::Run | Operation::Retry(_) => {
            let retry = match &command.operation {
                Operation::Retry(id) => Some(id.clone()),
                _ => None,
            };
            let source = match &command.source {
                Some(source) => source.clone(),
                None => {
                    service
                        .report(retry.as_deref().ok_or(USAGE)?)
                        .await?
                        .task
                        .source_home
                }
            };
            let source = crate::validate_source_home(&source, &command.home)?;
            if !command.source_stopped
                && !confirm_sources([(source.as_path(), command.home.as_path())], sanitize)?
            {
                return Ok((130, None));
            }
            stop_daemon(root, &command.home).await?;
            let report = terminal.run(service, source, true, retry).await?;
            let code = match report.task.status {
                TaskStatus::Completed => 0,
                TaskStatus::Partial => 2,
                TaskStatus::Cancelled => 130,
                _ => 1,
            };
            Ok((code, Some(serde_json::to_value(report)?)))
        }
    }
}
