use crate::{Result, args::Options, client, locale::Locale};
use std::{path::Path, process::Stdio, time::Duration};

const OFFLINE_MAINTENANCE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) async fn vacuum(
    options: &Options,
    database: Option<&Path>,
    locale: Locale,
) -> Result<()> {
    run_offline(options, database, "--vacuum", locale).await
}

pub(crate) async fn migrate(
    options: &Options,
    database: Option<&Path>,
    locale: Locale,
) -> Result<()> {
    run_offline(options, database, "--migrate", locale).await
}

async fn run_offline(
    options: &Options,
    database: Option<&Path>,
    flag: &str,
    locale: Locale,
) -> Result<()> {
    let server = client::server(options)?;
    if !server.program.is_file() {
        return Err(format!(
            "App Server binary is missing at {}; build dim-app-server or supply --server PATH",
            server.program.display()
        )
        .into());
    }
    let database = database
        .map(Path::to_path_buf)
        .unwrap_or_else(|| options.home.join("rust").join("dimcode.sqlite"));
    let note = client::startup_note_for(&database);
    let mut child = tokio::process::Command::new(&server.program)
        .args(server.subcommand())
        .arg(flag)
        .arg("--database")
        .arg(&database)
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut wait = client::StartupWait::new(&note, OFFLINE_MAINTENANCE_TIMEOUT, locale);
    let pid = child.id();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        wait.observe(pid);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    drop(wait);
    let output = child.wait_with_output().await?;
    if status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr.trim();
    Err(match message.strip_prefix("Error: ") {
        Some(message) => message.to_owned(),
        None if message.is_empty() => format!("Timeline maintenance failed ({status})"),
        None => message.to_owned(),
    }
    .into())
}
