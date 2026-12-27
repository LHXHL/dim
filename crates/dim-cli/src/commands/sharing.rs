pub(crate) mod account;

use crate::commands::devices::{Device, display_ip, link_label};
use serde::Deserialize;
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    process::Command,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Deserialize, Default)]
pub(crate) struct Status {
    pub name: String,
    pub enabled: bool,
    #[serde(rename = "lanEnabled")]
    pub lan_enabled: bool,
    #[serde(rename = "tailnetEnabled")]
    pub tailnet_enabled: bool,
    #[serde(rename = "tailnetConfig")]
    pub tailnet_config: LinkConfig,
    pub types: Vec<LinkStatus>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LinkRoute {
    pub address: String,
    pub interface: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LinkStatus {
    pub id: String,
    pub state: String,
    pub routes: Vec<LinkRoute>,
    pub error: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LinkConfig {
    pub allow: Option<String>,
    pub node: Option<String>,
}

pub(crate) fn installed() -> bool {
    crate::commands::update::launch_exe().is_ok_and(|exe| {
        exe.with_file_name(format!("dim-sharing{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    })
}

pub(crate) fn command(home: &Path) -> crate::Result<Command> {
    let path = crate::commands::update::launch_exe()?
        .with_file_name(format!("dim-sharing{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(path);
    cmd.arg("--home").arg(home.join("rust"));
    Ok(cmd)
}
pub(crate) fn run(home: &Path, args: &[String]) -> crate::Result<i32> {
    if args.is_empty()
        || !matches!(
            args[0].as_str(),
            "status"
                | "enable"
                | "disable"
                | "pair-code"
                | "reset"
                | "rename"
                | "forget"
                | "discover"
                | "connect"
                | "tailscale"
                | "method"
        )
    {
        return Err(
            "Use share status, enable, disable, rename NAME, pair-code, reset, tailscale, forget TARGET, discover or connect ADDRESS"
                .into(),
        );
    }
    let op = args[0].as_str();
    if std::io::stdout().is_terminal()
        && matches!(
            op,
            "discover"
                | "status"
                | "enable"
                | "disable"
                | "reset"
                | "rename"
                | "tailscale"
                | "method"
        )
        && !(matches!(op, "status" | "discover") && args.get(1).is_some_and(|arg| arg == "--json"))
    {
        let out = command(home)?
            .args(args)
            .stderr(std::process::Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return Ok(out.status.code().unwrap_or(1));
        }
        let mut stdout = std::io::stdout().lock();
        if op == "discover" {
            let devices: Vec<Device> = serde_json::from_slice(&out.stdout)?;
            if devices.is_empty() {
                writeln!(stdout, "No computers")?;
            }
            for d in devices {
                let ip = d
                    .routes
                    .iter()
                    .find_map(|r| display_ip(&r.endpoint))
                    .unwrap_or("");
                writeln!(stdout, "{}  {ip}", d.label)?;
            }
        } else {
            let status: Status = serde_json::from_slice(&out.stdout)?;
            writeln!(
                stdout,
                "{}  {}",
                status.name,
                if status.enabled { "on" } else { "off" }
            )?;
            for link in status.types {
                let ips = link
                    .routes
                    .iter()
                    .filter_map(|r| display_ip(&r.address))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(
                    stdout,
                    "{}  {}  {ips}",
                    link_label(&link.id),
                    link.error.as_deref().unwrap_or(&link.state)
                )?;
            }
            if let Some(error) = status.error {
                writeln!(stdout, "{error}")?;
            }
        }
        return Ok(0);
    }
    Ok(command(home)?.args(args).status()?.code().unwrap_or(1))
}
pub(crate) fn setting<T: serde::de::DeserializeOwned>(
    home: &Path,
    args: &[String],
) -> crate::Result<T> {
    let executable = crate::commands::update::restart_launcher()
        .map(Ok)
        .unwrap_or_else(crate::commands::update::launch_exe)?;
    let mut owner = Command::new(executable);
    let result = owner
        .env_remove("DIMCODE_TERMINAL_PROXY")
        .arg("--home")
        .arg(home)
        .arg("share")
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr)
            .trim()
            .to_owned()
            .into());
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}
pub(crate) fn unavailable(command: &str) -> String {
    format!(
        "{command} is unavailable through a shared connection. \
         Run it directly on the intended computer."
    )
}

pub(crate) fn proxy() -> Option<PathBuf> {
    std::env::var_os("DIMCODE_TERMINAL_PROXY").map(PathBuf::from)
}
pub(crate) async fn leaf_address(proxy: Option<&Path>, local: &str) -> crate::Result<String> {
    let Some(proxy) = proxy else {
        return Ok(local.to_owned());
    };
    let path = proxy.with_extension("leaf");
    #[cfg(unix)]
    let mut control = tokio::net::UnixStream::connect(path).await?;
    #[cfg(windows)]
    let mut control = dim_client::pipe::connect(path.to_str().ok_or("invalid leaf pipe")?)
        .await
        .map_err(|(_, err)| err)?;
    control.write_all(local.as_bytes()).await?;
    control.write_all(b"\n").await?;
    let mut address = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        BufReader::new(control.take(4097)).read_line(&mut address),
    )
    .await??;
    Ok(address
        .strip_suffix('\n')
        .ok_or("shared computer did not prepare its leaf listener")?
        .to_owned())
}
