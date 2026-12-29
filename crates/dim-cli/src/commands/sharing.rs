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

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PairedPeer {
    pub id: String,
    pub name: String,
    pub transport: String,
    #[serde(default)]
    pub legacy: bool,
    #[serde(default)]
    pub revoking: bool,
    #[serde(default)]
    pub paired_at: Option<String>,
    #[serde(default)]
    pub last_connected_at: Option<String>,
    pub connected: bool,
    pub active_connections: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RevokePeerResult {
    pub revoked: bool,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub legacy: bool,
    #[serde(default)]
    pub peers: Vec<PairedPeer>,
}

pub(crate) fn transport_label(transport: &str) -> &str {
    match transport {
        "lan" => "LAN",
        "tailscale" => "Tailscale",
        "legacy" => "LAN / Tailscale",
        other => other,
    }
}

pub(crate) fn format_timestamp(raw: &str) -> String {
    match raw.parse::<jiff::Timestamp>() {
        Ok(ts) => ts.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        Err(_) => crate::sanitize::safe_line(raw),
    }
}

fn format_paired_peers(peers: &[PairedPeer]) -> String {
    if peers.is_empty() {
        return "No paired computers\n".to_owned();
    }
    let mut out = String::new();
    for peer in peers {
        let status = if peer.revoking {
            if peer.connected {
                format!("revoking ({} active)", peer.active_connections)
            } else {
                "revoking".to_owned()
            }
        } else if peer.connected {
            if peer.active_connections > 1 {
                format!("online ({})", peer.active_connections)
            } else {
                "online".to_owned()
            }
        } else {
            "offline".to_owned()
        };
        let paired = peer
            .paired_at
            .as_deref()
            .map(format_timestamp)
            .unwrap_or_else(|| "—".to_owned());
        let last = peer
            .last_connected_at
            .as_deref()
            .map(format_timestamp)
            .unwrap_or_else(|| "never".to_owned());
        out.push_str(&format!(
            "{}  {}  {}  {}  paired {}  last {}\n",
            crate::sanitize::safe_line(&peer.id),
            crate::sanitize::safe_line(&peer.name),
            transport_label(&peer.transport),
            status,
            paired,
            last,
        ));
    }
    out
}

fn format_revoke_result(result: &RevokePeerResult) -> String {
    format!(
        "Revoked {} ({})\n",
        crate::sanitize::safe_line(&result.name),
        crate::sanitize::safe_line(&result.id),
    )
}

fn parse_peers_args(args: &[String]) -> crate::Result<bool> {
    match args {
        [] => Ok(false),
        [flag] if flag == "--json" => Ok(true),
        _ => Err("Use share peers [--json]".into()),
    }
}

fn parse_revoke_args(args: &[String]) -> crate::Result<(&str, bool)> {
    let mut id: Option<&str> = None;
    let mut json = false;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if id.is_none() && !arg.starts_with('-') {
            id = Some(arg.as_str());
        } else {
            return Err("Use share revoke ID [--json]".into());
        }
    }
    let Some(id) = id.filter(|value| !value.is_empty()) else {
        return Err("Use share revoke ID [--json]".into());
    };
    Ok((id, json))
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
                | "peers"
                | "revoke"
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
            "Use share status, enable, disable, rename NAME, pair-code, peers, revoke ID, reset, tailscale, forget TARGET, discover or connect ADDRESS"
                .into(),
        );
    }
    let op = args[0].as_str();
    if op == "peers" {
        let json = parse_peers_args(&args[1..])?;
        let out = command(home)?
            .arg("peers")
            .stderr(std::process::Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return Ok(out.status.code().unwrap_or(1));
        }
        let mut stdout = std::io::stdout().lock();
        if json || !std::io::stdout().is_terminal() {
            stdout.write_all(&out.stdout)?;
        } else {
            let peers: Vec<PairedPeer> = serde_json::from_slice(&out.stdout)?;
            stdout.write_all(format_paired_peers(&peers).as_bytes())?;
        }
        return Ok(0);
    }
    if op == "revoke" {
        let (id, json) = parse_revoke_args(&args[1..])?;
        let out = command(home)?
            .args(["revoke", id])
            .stderr(std::process::Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return Ok(out.status.code().unwrap_or(1));
        }
        let mut stdout = std::io::stdout().lock();
        if json || !std::io::stdout().is_terminal() {
            stdout.write_all(&out.stdout)?;
        } else {
            let result: RevokePeerResult = serde_json::from_slice(&out.stdout)?;
            stdout.write_all(format_revoke_result(&result).as_bytes())?;
        }
        return Ok(0);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_peers_and_revoke_arguments_strictly() {
        assert!(!parse_peers_args(&[]).unwrap());
        assert!(parse_peers_args(&["--json".into()]).unwrap());
        assert!(parse_peers_args(&["extra".into()]).is_err());

        assert_eq!(
            parse_revoke_args(&["peer-1".into()]).unwrap(),
            ("peer-1", false)
        );
        assert_eq!(
            parse_revoke_args(&["peer-1".into(), "--json".into()]).unwrap(),
            ("peer-1", true)
        );
        assert_eq!(
            parse_revoke_args(&["--json".into(), "legacy".into()]).unwrap(),
            ("legacy", true)
        );
        assert!(parse_revoke_args(&[]).is_err());
        assert!(parse_revoke_args(&["--json".into()]).is_err());
        assert!(parse_revoke_args(&["a".into(), "b".into()]).is_err());
    }

    #[test]
    fn formats_paired_peers_and_revoke_output_for_humans() {
        assert_eq!(format_paired_peers(&[]), "No paired computers\n");
        let peers = vec![
            PairedPeer {
                id: "peer-1".into(),
                name: "Studio Mac".into(),
                transport: "lan".into(),
                legacy: false,
                revoking: false,
                paired_at: Some("2026-12-29T01:02:00Z".into()),
                last_connected_at: Some("2026-12-29T03:04:00Z".into()),
                connected: true,
                active_connections: 2,
            },
            PairedPeer {
                id: "legacy".into(),
                name: "Pre-upgrade pairings (shared credential)".into(),
                transport: "legacy".into(),
                legacy: true,
                revoking: false,
                paired_at: None,
                last_connected_at: None,
                connected: false,
                active_connections: 0,
            },
            PairedPeer {
                id: "peer-2".into(),
                name: "Stuck Box".into(),
                transport: "tailscale".into(),
                legacy: false,
                revoking: true,
                paired_at: Some("2026-12-29T02:00:00Z".into()),
                last_connected_at: None,
                connected: true,
                active_connections: 1,
            },
        ];
        let text = format_paired_peers(&peers);
        assert!(
            text.contains("peer-1  Studio Mac  LAN  online (2)"),
            "{text}"
        );
        assert!(text.contains("paired 2026-12-29 01:02 UTC"), "{text}");
        assert!(text.contains("last 2026-12-29 03:04 UTC"), "{text}");
        assert!(
            text.contains(
                "legacy  Pre-upgrade pairings (shared credential)  LAN / Tailscale  offline  paired —  last never"
            ),
            "{text}"
        );
        assert!(
            text.contains("peer-2  Stuck Box  Tailscale  revoking (1 active)"),
            "{text}"
        );

        let revoked = RevokePeerResult {
            revoked: true,
            id: "peer-1".into(),
            name: "Studio Mac".into(),
            legacy: false,
            peers: vec![],
        };
        assert_eq!(
            format_revoke_result(&revoked),
            "Revoked Studio Mac (peer-1)\n"
        );
    }
}
