use crate::{Result, args::Options, client::Client};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::PathBuf;

#[derive(Serialize)]
struct EmptyRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DisconnectRequest<'a> {
    name: &'a str,
}

#[derive(Clone, Debug)]
pub(crate) enum LinkCommand {
    List,
    Install {
        plugin: String,
        release_url: Option<String>,
        force: bool,
    },
    Add {
        id: String,
        plugin: String,
        config: Option<String>,
        config_file: Option<PathBuf>,
        address: Option<String>,
        token_file: Option<String>,
        ca: Option<String>,
        cert: Option<String>,
        key: Option<String>,
        enabled: bool,
        auto_install: bool,
        release_url: Option<String>,
    },
    Remove {
        id: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum ExposeCommand {
    Status,
    Set {
        enabled: bool,
        target: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum ShareCommand {
    List,
    Connect {
        address: String,
        target: Option<String>,
        identity: Option<String>,
    },
    Disconnect {
        target: String,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum Command {
    List,
    Connect {
        name: String,
        template: Option<String>,
        timeout_seconds: Option<u64>,
        remote_root: Option<String>,
        endpoint_binary: Option<String>,
        remote_binary_path: Option<String>,
        ready_timeout_seconds: Option<u64>,
    },
    Disconnect {
        name: String,
    },
    Expose(ExposeCommand),
    Share(ShareCommand),
    Link(LinkCommand),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvManifest {
    os: String,
    arch: String,
    home: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvSnapshot {
    target: String,
    online: bool,
    services: Vec<String>,
    manifest: Option<EnvManifest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListReply {
    environments: Vec<EnvSnapshot>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectRequest {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint_binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ready_timeout_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectStatus {
    target: String,
    sandbox_id: String,
    remote_root: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectReply {
    status: ConnectStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DisconnectReply {
    disconnected: bool,
}

pub(crate) async fn run(client: &mut Client, options: &Options, command: Command) -> Result<i32> {
    match command {
        Command::List => list(client, options).await,
        Command::Connect {
            name,
            template,
            timeout_seconds,
            remote_root,
            endpoint_binary,
            remote_binary_path,
            ready_timeout_seconds,
        } => {
            connect(
                client,
                options,
                ConnectRequest {
                    name,
                    template,
                    timeout_seconds,
                    remote_root,
                    endpoint_binary,
                    remote_binary_path,
                    ready_timeout_seconds,
                },
            )
            .await
        }
        Command::Disconnect { name } => disconnect(client, options, &name).await,
        Command::Expose(expose) => run_expose(client, options, expose).await,
        Command::Share(share) => run_share(client, options, share).await,
        Command::Link(link) => run_link(client, options, link).await,
    }
}

async fn list(client: &mut Client, options: &Options) -> Result<i32> {
    if !client.supports(&["environments.list"]) {
        return Err("This daemon does not provide execution environment management".into());
    }
    let raw: Value = client
        .typed("environments.list", serde_json::to_value(EmptyRequest {})?)
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: ListReply = serde_json::from_value(raw)?;
    if reply.environments.is_empty() {
        println!("No execution environments available.");
        return Ok(0);
    }
    println!(
        "{:<20} {:<9} {:<10} {:<10} {:<24} SERVICES",
        "TARGET", "STATUS", "OS", "ARCH", "HOME"
    );
    for env in reply.environments {
        let status = if env.online { "online" } else { "offline" };
        let (os, arch, home) = match env.manifest {
            Some(m) => (m.os, m.arch, m.home),
            None => ("-".into(), "-".into(), "-".into()),
        };
        let services = if env.services.is_empty() {
            "-".to_owned()
        } else {
            env.services.join(",")
        };
        println!(
            "{:<20} {:<9} {:<10} {:<10} {:<24} {}",
            crate::sanitize::safe(&env.target),
            status,
            crate::sanitize::safe(&os),
            crate::sanitize::safe(&arch),
            crate::sanitize::safe(&home),
            crate::sanitize::safe(&services),
        );
    }
    Ok(0)
}

async fn connect(client: &mut Client, options: &Options, request: ConnectRequest) -> Result<i32> {
    if !client.supports(&["environments.e2b.connect"]) {
        return Err("This daemon does not provide E2B sandbox connections".into());
    }
    let raw: Value = client
        .typed("environments.e2b.connect", serde_json::to_value(&request)?)
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: ConnectReply = serde_json::from_value(raw)?;
    println!(
        "Connected {} (sandbox: {}, root: {})",
        crate::sanitize::safe(&reply.status.target),
        crate::sanitize::safe(&reply.status.sandbox_id),
        crate::sanitize::safe(&reply.status.remote_root),
    );
    Ok(0)
}

async fn disconnect(client: &mut Client, options: &Options, name: &str) -> Result<i32> {
    if !client.supports(&["environments.e2b.disconnect"]) {
        return Err("This daemon does not provide E2B sandbox connections".into());
    }
    let raw: Value = client
        .typed(
            "environments.e2b.disconnect",
            serde_json::to_value(DisconnectRequest { name })?,
        )
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: DisconnectReply = serde_json::from_value(raw)?;
    if reply.disconnected {
        println!("Disconnected {}", crate::sanitize::safe(name));
    } else {
        println!(
            "Environment {} was not connected",
            crate::sanitize::safe(name)
        );
    }
    Ok(0)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkStatusEntry {
    id: String,
    name: String,
    enabled: bool,
    state: String,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AvailableLinkPlugin {
    kind: String,
    version: String,
    installed: bool,
    plugins: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinksListReply {
    links: Vec<LinkStatusEntry>,
    #[serde(default)]
    available_plugins: Vec<AvailableLinkPlugin>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkSetRequest {
    id: String,
    name: String,
    config: Value,
    enabled: bool,
    auto_install: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkInstallRequest<'a> {
    plugin: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_url: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkInstallReply {
    kind: String,
    binary: String,
    version: String,
    binary_path: String,
    already_installed: bool,
    #[serde(default)]
    reload_errors: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkRemoveRequest<'a> {
    id: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkRemoveReply {
    removed: bool,
    id: String,
}

pub(crate) fn normalize_link_plugin_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("go:") {
        trimmed.to_owned()
    } else if trimmed.starts_with("link-") {
        format!("go:{trimmed}")
    } else {
        format!("go:link-{trimmed}")
    }
}

async fn run_link(client: &mut Client, options: &Options, command: LinkCommand) -> Result<i32> {
    match command {
        LinkCommand::List => link_list(client, options).await,
        LinkCommand::Install {
            plugin,
            release_url,
            force,
        } => link_install(client, options, &plugin, release_url.as_deref(), force).await,
        LinkCommand::Add {
            id,
            plugin,
            config,
            config_file,
            address,
            token_file,
            ca,
            cert,
            key,
            enabled,
            auto_install,
            release_url,
        } => {
            let config = resolve_link_config(
                config.as_deref(),
                config_file.as_deref(),
                address,
                token_file,
                ca,
                cert,
                key,
            )?;
            let name = normalize_link_plugin_name(&plugin);
            link_set(
                client,
                options,
                LinkSetRequest {
                    id,
                    name,
                    config,
                    enabled,
                    auto_install,
                    release_url,
                },
            )
            .await
        }
        LinkCommand::Remove { id } => link_remove(client, options, &id).await,
    }
}

fn resolve_link_config(
    inline_json: Option<&str>,
    config_file: Option<&std::path::Path>,
    address: Option<String>,
    token_file: Option<String>,
    ca: Option<String>,
    cert: Option<String>,
    key: Option<String>,
) -> Result<Value> {
    let has_shorthand = address.is_some()
        || token_file.is_some()
        || ca.is_some()
        || cert.is_some()
        || key.is_some();
    if inline_json.is_some() && config_file.is_some() {
        return Err("Cannot combine --config and --config-file".into());
    }
    if has_shorthand && (inline_json.is_some() || config_file.is_some()) {
        return Err(
            "Cannot combine --config/--config-file with --address/--token-file/--ca/--cert/--key"
                .into(),
        );
    }
    if let Some(raw) = inline_json {
        let parsed: Value =
            serde_json::from_str(raw).map_err(|error| format!("Invalid --config JSON: {error}"))?;
        if !parsed.is_object() {
            return Err("--config must be a JSON object".into());
        }
        return Ok(parsed);
    }
    if let Some(path) = config_file {
        let raw = if path.as_os_str() == "-" {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        } else {
            std::fs::read_to_string(path)?
        };
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|error| format!("Invalid link config JSON: {error}"))?;
        if !parsed.is_object() {
            return Err("Link config file must contain a JSON object".into());
        }
        return Ok(parsed);
    }
    let mut map = Map::new();
    if let Some(value) = address {
        map.insert("address".into(), Value::String(value));
    }
    if let Some(value) = token_file {
        map.insert("tokenFile".into(), Value::String(value));
    }
    if let Some(value) = ca {
        map.insert("ca".into(), Value::String(value));
    }
    if let Some(value) = cert {
        map.insert("cert".into(), Value::String(value));
    }
    if let Some(value) = key {
        map.insert("key".into(), Value::String(value));
    }
    Ok(Value::Object(map))
}

async fn link_list(client: &mut Client, options: &Options) -> Result<i32> {
    if !client.supports(&["environments.links.list"]) {
        return Err("This daemon does not provide remote link management".into());
    }
    let raw: Value = client
        .typed(
            "environments.links.list",
            serde_json::to_value(EmptyRequest {})?,
        )
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: LinksListReply = serde_json::from_value(raw)?;
    if reply.links.is_empty() {
        println!("No remote links configured.");
    } else {
        println!(
            "{:<20} {:<28} {:<8} {:<12} ERROR",
            "ID", "PLUGIN", "ENABLED", "STATE"
        );
        for link in reply.links {
            println!(
                "{:<20} {:<28} {:<8} {:<12} {}",
                crate::sanitize::safe(&link.id),
                crate::sanitize::safe(&link.name),
                if link.enabled { "yes" } else { "no" },
                crate::sanitize::safe(&link.state),
                crate::sanitize::safe(link.error.as_deref().unwrap_or("-")),
            );
        }
    }
    if !reply.available_plugins.is_empty() {
        println!("\nOfficial rutis-network plugins:");
        println!("{:<14} {:<10} {:<10} ROWS", "PLUGIN", "VERSION", "STATUS");
        for plugin in reply.available_plugins {
            println!(
                "{:<14} {:<10} {:<10} {}",
                crate::sanitize::safe(&plugin.kind),
                crate::sanitize::safe(&plugin.version),
                if plugin.installed {
                    "installed"
                } else {
                    "available"
                },
                crate::sanitize::safe(&plugin.plugins.join(", ")),
            );
        }
    }
    Ok(0)
}

async fn link_install(
    client: &mut Client,
    options: &Options,
    plugin: &str,
    release_url: Option<&str>,
    force: bool,
) -> Result<i32> {
    if !client.supports(&["environments.links.install"]) {
        return Err("This daemon does not provide remote link plugin installation".into());
    }
    let raw: Value = client
        .typed(
            "environments.links.install",
            serde_json::to_value(LinkInstallRequest {
                plugin,
                release_url,
                force,
            })?,
        )
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: LinkInstallReply = serde_json::from_value(raw)?;
    let verb = if reply.already_installed {
        "Already installed"
    } else {
        "Installed"
    };
    println!(
        "{verb} {} ({} {}) at {}",
        crate::sanitize::safe(&reply.kind),
        crate::sanitize::safe(&reply.binary),
        crate::sanitize::safe(&reply.version),
        crate::sanitize::safe(&reply.binary_path),
    );
    for error in reply.reload_errors {
        eprintln!("Warning: reload failed: {}", crate::sanitize::safe(&error));
    }
    Ok(0)
}

async fn link_set(client: &mut Client, options: &Options, request: LinkSetRequest) -> Result<i32> {
    if !client.supports(&["environments.links.set"]) {
        return Err("This daemon does not provide remote link management".into());
    }
    let raw: Value = client
        .typed("environments.links.set", serde_json::to_value(&request)?)
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: LinkStatusEntry = serde_json::from_value(raw)?;
    println!(
        "Configured link {} ({}) [{}]",
        crate::sanitize::safe(&reply.id),
        crate::sanitize::safe(&reply.name),
        crate::sanitize::safe(&reply.state),
    );
    if let Some(error) = reply.error {
        println!("Note: {}", crate::sanitize::safe(&error));
    }
    Ok(0)
}

async fn link_remove(client: &mut Client, options: &Options, id: &str) -> Result<i32> {
    if !client.supports(&["environments.links.remove"]) {
        return Err("This daemon does not provide remote link management".into());
    }
    let raw: Value = client
        .typed(
            "environments.links.remove",
            serde_json::to_value(LinkRemoveRequest { id })?,
        )
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(0);
    }
    let reply: LinkRemoveReply = serde_json::from_value(raw)?;
    if reply.removed {
        println!("Removed link {}", crate::sanitize::safe(&reply.id));
    }
    Ok(0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExposureSetRequest<'a> {
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExposureStatusReply {
    available: bool,
    enabled: bool,
    target: String,
    active_connections: usize,
    cli_override: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedPeerRoute {
    #[serde(rename = "type")]
    kind: String,
    address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedPeerEntry {
    label: String,
    identity: String,
    verified: bool,
    routes: Vec<SharedPeerRoute>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MountedSharedEnvEntry {
    target: String,
    address: String,
    name: String,
    remote_target: String,
    link_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedPeersReply {
    available: bool,
    peers: Vec<SharedPeerEntry>,
    mounted: Vec<MountedSharedEnvEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SharedConnectRequest<'a> {
    address: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SharedDisconnectRequest<'a> {
    target: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedDisconnectReply {
    disconnected: bool,
    target: String,
}

async fn run_expose(client: &mut Client, options: &Options, command: ExposeCommand) -> Result<i32> {
    match command {
        ExposeCommand::Status => {
            if !client.supports(&["environments.exposure.status"]) {
                return Err(
                    "This daemon does not provide remote execution exposure controls".into(),
                );
            }
            let raw: Value = client
                .typed(
                    "environments.exposure.status",
                    serde_json::to_value(EmptyRequest {})?,
                )
                .await?;
            if options.json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
                return Ok(0);
            }
            let status: ExposureStatusReply = serde_json::from_value(raw)?;
            print_exposure_status(&status);
            Ok(0)
        }
        ExposeCommand::Set { enabled, target } => {
            if !client.supports(&["environments.exposure.set"]) {
                return Err(
                    "This daemon does not provide remote execution exposure controls".into(),
                );
            }
            let raw: Value = client
                .typed(
                    "environments.exposure.set",
                    serde_json::to_value(ExposureSetRequest {
                        enabled,
                        target: target.as_deref(),
                    })?,
                )
                .await?;
            if options.json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
                return Ok(0);
            }
            let status: ExposureStatusReply = serde_json::from_value(raw)?;
            print_exposure_status(&status);
            Ok(0)
        }
    }
}

fn print_exposure_status(status: &ExposureStatusReply) {
    let state = if !status.available {
        "unavailable"
    } else if status.enabled {
        "enabled"
    } else {
        "disabled"
    };
    let override_note = if status.cli_override {
        " (CLI --expose-env override)"
    } else {
        ""
    };
    println!(
        "Remote execution exposure: {state} (target: {}, active connections: {}){override_note}",
        crate::sanitize::safe(&status.target),
        status.active_connections,
    );
}

async fn run_share(client: &mut Client, options: &Options, command: ShareCommand) -> Result<i32> {
    match command {
        ShareCommand::List => {
            if !client.supports(&["environments.shared.peers"]) {
                return Err(
                    "This daemon does not provide paired Remote Access environments".into(),
                );
            }
            let raw: Value = client
                .typed(
                    "environments.shared.peers",
                    serde_json::to_value(EmptyRequest {})?,
                )
                .await?;
            if options.json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
                return Ok(0);
            }
            let reply: SharedPeersReply = serde_json::from_value(raw)?;
            if !reply.mounted.is_empty() {
                println!("{:<20} {:<12} {:<24} ADDRESS", "TARGET", "LINK", "COMPUTER");
                for env in reply.mounted {
                    println!(
                        "{:<20} {:<12} {:<24} {}",
                        crate::sanitize::safe(&env.target),
                        crate::sanitize::safe(&env.link_type),
                        crate::sanitize::safe(&env.name),
                        crate::sanitize::safe(&env.address),
                    );
                }
            } else {
                println!("No paired computer environments currently mounted.");
            }
            if !reply.available {
                println!("\nRemote Access helper (dim-sharing) is unavailable on this server.");
            } else if reply.peers.is_empty() {
                println!(
                    "\nNo paired Remote Access computers found (pair first via `dimcode share`)."
                );
            } else {
                println!("\nPaired Remote Access computers:");
                println!("{:<20} {:<10} ROUTES", "COMPUTER", "PAIRED");
                for peer in reply.peers {
                    let routes: Vec<String> = peer
                        .routes
                        .iter()
                        .map(|route| format!("{} ({})", route.address, route.kind))
                        .collect();
                    let status = if peer.verified { "yes" } else { "unverified" };
                    let id_hint = if peer.identity.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", crate::sanitize::safe(&peer.identity))
                    };
                    println!(
                        "{:<20} {:<10} {}{}",
                        crate::sanitize::safe(&peer.label),
                        status,
                        crate::sanitize::safe(&routes.join(", ")),
                        id_hint,
                    );
                }
            }
            Ok(0)
        }
        ShareCommand::Connect {
            address,
            target,
            identity,
        } => {
            if !client.supports(&["environments.shared.connect"]) {
                return Err(
                    "This daemon does not provide paired Remote Access environments".into(),
                );
            }
            let raw: Value = client
                .typed(
                    "environments.shared.connect",
                    serde_json::to_value(SharedConnectRequest {
                        address: &address,
                        target: target.as_deref(),
                        identity: identity.as_deref(),
                    })?,
                )
                .await?;
            if options.json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
                return Ok(0);
            }
            let mounted: MountedSharedEnvEntry = serde_json::from_value(raw)?;
            println!(
                "Mounted paired computer {} as {} (remote target: {}, via {})",
                crate::sanitize::safe(&mounted.name),
                crate::sanitize::safe(&mounted.target),
                crate::sanitize::safe(&mounted.remote_target),
                crate::sanitize::safe(&mounted.link_type),
            );
            Ok(0)
        }
        ShareCommand::Disconnect { target } => {
            if !client.supports(&["environments.shared.disconnect"]) {
                return Err(
                    "This daemon does not provide paired Remote Access environments".into(),
                );
            }
            let raw: Value = client
                .typed(
                    "environments.shared.disconnect",
                    serde_json::to_value(SharedDisconnectRequest { target: &target })?,
                )
                .await?;
            if options.json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
                return Ok(0);
            }
            let reply: SharedDisconnectReply = serde_json::from_value(raw)?;
            if reply.disconnected {
                println!(
                    "Disconnected shared environment {}",
                    crate::sanitize::safe(&reply.target)
                );
            } else {
                println!(
                    "Shared environment {} was not mounted",
                    crate::sanitize::safe(&reply.target)
                );
            }
            Ok(0)
        }
    }
}
