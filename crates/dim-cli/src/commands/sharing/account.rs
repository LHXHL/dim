use crate::{Result, client, line_client::input::Input, locale::Locale};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{IsTerminal, Write},
    process::Stdio,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    credential_epoch: String,
    generation: u64,
    account: Option<Identity>,
}
#[derive(Deserialize)]
struct Identity {
    issuer: String,
    subject: String,
}
#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Principal {
    issuer: String,
    subject: String,
    credential_epoch: String,
    generation: u64,
}

async fn principal(client: &mut client::Client) -> Result<Principal> {
    let snapshot: Snapshot = client
        .typed(
            "account.status",
            crate::commands::login::target("account", "dimcode-api-oauth"),
        )
        .await?;
    let identity = snapshot
        .account
        .ok_or("Sign in to Dim before claiming an invitation.")?;
    Ok(Principal {
        issuer: identity.issuer,
        subject: identity.subject,
        credential_epoch: snapshot.credential_epoch,
        generation: snapshot.generation,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    client_id: String,
    redirect_uri: String,
    manager: String,
    scopes: Vec<String>,
}

#[derive(Serialize)]
struct Setup<'a> {
    #[serde(flatten)]
    registration: Registration,
    operation: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
}

#[derive(Deserialize)]
struct Computer {
    label: String,
    selector: String,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
enum Event {
    Account,
    Browser {
        url: String,
    },
    Computers {
        #[serde(default)]
        computers: Vec<Computer>,
    },
    Claimed,
}

async fn write_request(
    pipe: &mut tokio::process::ChildStdin,
    value: &impl Serialize,
) -> Result<()> {
    let mut data = serde_json::to_vec(value)?;
    data.push(b'\n');
    pipe.write_all(&data).await?;
    Ok(())
}

pub(crate) async fn run(
    options: &crate::args::Options,
    locale: Locale,
    arguments: &[String],
) -> Result<i32> {
    if let [op, selector, rest @ ..] = arguments
        && op == "connect"
    {
        let status = tokio::process::Command::from(super::command(&options.home)?)
            .args(["account-connect", selector])
            .args(rest)
            .kill_on_drop(true)
            .status()
            .await?;
        return Ok(status.code().unwrap_or(1));
    }
    let operation = match arguments {
        [op] if matches!(op.as_str(), "claim" | "computers") => op.as_str(),
        _ => return Err("Use share account claim, computers, or connect SELECTOR.".into()),
    };
    let mut local = options.clone();
    local.action = crate::args::Action::Chat;
    let mut client = match client::connect_local(&local, false, locale).await? {
        Some(link) => link.client,
        None => {
            client::connect_local(&local, true, locale)
                .await?
                .ok_or("Local App Server is unavailable.")?
                .client
        }
    };
    let account = principal(&mut client).await?;
    let config = option_env!("DIM_REMOTE_ACCESS_PROFILES")
        .filter(|text| !text.is_empty())
        .ok_or("This build has no Dim account remote access registration.")?;
    let mut profiles: BTreeMap<String, Registration> = serde_json::from_str(config)
        .map_err(|_| "Invalid remote access registration in this build.")?;
    let registration = profiles
        .remove(&account.issuer)
        .ok_or("This build has no remote access registration for the signed-in account.")?;
    let code = if operation == "claim" {
        Some(invitation_code().await?)
    } else {
        None
    };
    let setup = Setup {
        registration,
        operation,
        code: code.as_deref().map(str::trim),
    };
    let mut command = tokio::process::Command::from(super::command(&options.home)?);
    let mut child = command
        .arg("account-client")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut request = child.stdin.take().ok_or("No account request channel.")?;
    let mut events =
        BufReader::new(child.stdout.take().ok_or("No account reply channel.")?).lines();
    write_request(&mut request, &setup).await?;
    let mut result = None;
    while let Some(line) = events.next_line().await? {
        match serde_json::from_str(&line)? {
            Event::Account => {
                let latest = principal(&mut client).await?;
                if latest != account {
                    return Err("The signed-in Dim account changed.".into());
                }
                write_request(&mut request, &latest).await?;
            }
            Event::Browser { url } => {
                if !crate::commands::browser::open(&url) {
                    eprintln!("Open {}", crate::sanitize::safe(&url));
                }
            }
            reply @ (Event::Claimed | Event::Computers { .. }) => result = Some(reply),
        }
    }
    if !child.wait().await?.success() {
        return Ok(1);
    }
    match (operation, result) {
        ("claim", Some(Event::Claimed)) => println!("Invitation accepted."),
        ("computers", Some(Event::Computers { computers })) if computers.is_empty() => {
            println!("No authorized computers")
        }
        ("computers", Some(Event::Computers { computers })) => {
            for computer in computers {
                println!(
                    "{}  {}",
                    computer.selector,
                    crate::sanitize::safe_line(&computer.label)
                );
            }
        }
        _ => return Err("The account service did not confirm the operation.".into()),
    }
    Ok(0)
}

async fn invitation_code() -> Result<String> {
    if std::io::stdin().is_terminal() {
        let mut input = Input::new()?;
        let _echo = input.hide_echo()?;
        eprint!("Invitation code: ");
        std::io::stderr().flush()?;
        let line = input
            .line()
            .await?
            .ok_or("An invitation code is required.")?;
        eprintln!();
        Ok(line)
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line)
    }
}
