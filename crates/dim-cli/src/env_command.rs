use crate::{Result, args::Options, client::Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize)]
struct EmptyRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DisconnectRequest<'a> {
    name: &'a str,
}

#[derive(Clone, Debug)]
pub enum Command {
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

pub async fn run(client: &mut Client, options: &Options, command: Command) -> Result<i32> {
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
