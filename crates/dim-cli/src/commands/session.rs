use crate::{
    Result,
    client::{Client, RpcError},
    model::session::RenameReply,
    sanitize::safe,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{IsTerminal, Write},
    time::Duration,
};

const RENAME_UNSUPPORTED: &str = "This daemon does not support renaming Sessions";
pub(crate) const DELETE_UNSUPPORTED: &str = "This daemon does not support deleting Sessions";
const CLEANUP_UNSUPPORTED: &str = "This daemon does not support cleaning up Sessions";
const TOO_OLD: &str =
    "This App Server is too old to clean up Sessions safely; nothing was deleted.";

#[derive(Deserialize)]
struct Renamed {
    title: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Deleted {
    #[serde(default)]
    pub(crate) deleted: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    session_id: String,
    updated_at: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    running: bool,
    #[serde(default)]
    attached_clients: usize,
    #[serde(default)]
    origin: Option<String>,
}

impl Summary {
    fn active_reason(&self) -> Option<String> {
        let mut reasons = Vec::new();
        if self.running {
            reasons.push("running".to_owned());
        }
        match self.attached_clients {
            0 => {}
            1 => reasons.push("1 client attached".to_owned()),
            clients => reasons.push(format!("{clients} clients attached")),
        }
        (!reasons.is_empty()).then(|| reasons.join(", "))
    }
    fn resumable(&self) -> bool {
        matches!(self.origin.as_deref(), None | Some("client" | "unknown"))
    }
}

pub(crate) async fn rename(
    client: &mut Client,
    session_id: &str,
    title: Option<&str>,
) -> Result<()> {
    match set_title(client, session_id, title).await {
        RenameReply::Titled(title) => {
            println!("Renamed to {}", one_line(&title));
            Ok(())
        }
        RenameReply::Untitled => {
            println!("The Session is now untitled.");
            Ok(())
        }
        RenameReply::Unsupported => Err(RENAME_UNSUPPORTED.into()),
        RenameReply::Failed(message) => Err(message.into()),
    }
}

pub(crate) async fn set_title(
    client: &mut Client,
    session_id: &str,
    title: Option<&str>,
) -> RenameReply {
    match client
        .typed::<Renamed>(
            "session.rename",
            json!({"sessionId": session_id, "title": title}),
        )
        .await
    {
        Ok(renamed) => match renamed.title {
            Some(title) => RenameReply::Titled(title),
            None => RenameReply::Untitled,
        },
        Err(error) => match crate::client::app_error(&error) {
            Some("unknown_method") => RenameReply::Unsupported,
            _ => RenameReply::Failed(error.to_string()),
        },
    }
}

pub(crate) async fn delete(client: &mut Client, session_id: &str) -> Result<()> {
    if !client.supports(&["session.delete"]) {
        return Err(DELETE_UNSUPPORTED.into());
    }
    let reply: Deleted = client
        .typed("session.delete", json!({"sessionId": session_id}))
        .await?;
    if reply.deleted == Some(false) {
        return Err(format!(
            "Nothing was removed: no stored Session {}.",
            one_line(session_id)
        )
        .into());
    }
    println!("Deleted {}", one_line(session_id));
    Ok(())
}

pub(crate) async fn cleanup(
    client: &mut Client,
    older_than: Option<Duration>,
    keep: Option<usize>,
    yes: bool,
) -> Result<i32> {
    if !client.supports(&["session.delete", "session.summaries"]) {
        return Err(CLEANUP_UNSUPPORTED.into());
    }
    let mut sessions = summaries(client).await?;
    sessions.retain(Summary::resumable);
    sessions.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    let now = now_ms();
    let (selected, nothing_selected): (Vec<Summary>, String) = match (older_than, keep) {
        (Some(age), _) => {
            let cutoff = now.saturating_sub(age.as_millis().try_into().unwrap_or(u64::MAX));
            (
                sessions
                    .into_iter()
                    .filter(|session| session.updated_at <= cutoff)
                    .collect(),
                format!(
                    "Nothing to delete: no Session is older than {}.",
                    age_label(age)
                ),
            )
        }
        (None, Some(keep)) => (
            sessions.into_iter().skip(keep).collect(),
            format!("Nothing to delete: --keep {keep} keeps every Session."),
        ),
        (None, None) => return Err("session cleanup needs --older-than or --keep".into()),
    };
    let (active, selected): (Vec<Summary>, Vec<Summary>) = selected
        .into_iter()
        .partition(|session| session.active_reason().is_some());
    if selected.is_empty() && active.is_empty() {
        println!("{nothing_selected}");
        return Ok(0);
    }
    for session in &selected {
        println!(
            "{}\t{}\t{}{}",
            one_line(&session.session_id),
            session_title(session),
            crate::ui::sessions_panel::relative_time(session.updated_at, now),
            if session.closed { "\tclosed" } else { "" }
        );
    }
    if !active.is_empty() {
        println!("Kept (active):");
        for session in &active {
            println!(
                "{}\t{}\t{}\t{}",
                one_line(&session.session_id),
                session_title(session),
                crate::ui::sessions_panel::relative_time(session.updated_at, now),
                session
                    .active_reason()
                    .expect("an active Session has a reason")
            );
        }
    }
    if selected.is_empty() {
        println!("Nothing to delete: every matching Session is active.");
        return Ok(0);
    }
    if !yes && !confirmed(selected.len())? {
        println!("Nothing was deleted.");
        return Ok(0);
    }
    let mut deleted = 0;
    let mut failed = Vec::new();
    let mut refused = Vec::new();
    for session in &selected {
        match client
            .typed::<Deleted>(
                "session.delete",
                json!({"sessionId": session.session_id, "requireInactive": true}),
            )
            .await
        {
            Ok(Deleted {
                deleted: Some(false),
            }) => println!("Already gone: {}", one_line(&session.session_id)),
            Ok(_) => {
                deleted += 1;
                println!("Deleted {}", one_line(&session.session_id));
            }
            Err(error) => match crate::client::app_error(&error) {
                Some("session_active") => refused.push((session, reason(&error))),
                Some("invalid_params") if deleted == 0 && failed.is_empty() => {
                    return Err(TOO_OLD.into());
                }
                _ => {
                    eprintln!(
                        "Cannot delete {}: {}",
                        one_line(&session.session_id),
                        crate::sanitize::safe(&error.to_string()).replace('\n', " ")
                    );
                    failed.push(session.session_id.clone());
                }
            },
        }
    }
    if !refused.is_empty() {
        println!("Kept (in use at the delete):");
        for (session, why) in &refused {
            println!(
                "{}\t{}\t{}\t{}",
                one_line(&session.session_id),
                session_title(session),
                crate::ui::sessions_panel::relative_time(session.updated_at, now),
                why
            );
        }
    }
    if deleted == 0 && failed.is_empty() && !refused.is_empty() {
        println!("Nothing to delete: every matching Session is active.");
    }
    if failed.is_empty() {
        return Ok(0);
    }
    eprintln!("Retry each failed Session:");
    for id in &failed {
        eprintln!("dimcode session delete {}", one_line(id));
    }
    Ok(1)
}

fn confirmed(count: usize) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Err(
            "Cleanup deletes Sessions and this is not a terminal; pass --yes to delete without a prompt"
                .into(),
        );
    }
    eprint!("Delete {count} Sessions? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn session_title(session: &Summary) -> String {
    session
        .title
        .as_deref()
        .map(one_line)
        .unwrap_or_else(|| "-".into())
}

async fn summaries(client: &mut Client) -> Result<Vec<Summary>> {
    match client
        .typed("session.summaries", json!({"includeClosed": true}))
        .await
    {
        Ok(sessions) => Ok(sessions),
        Err(error) if crate::client::app_error(&error) == Some("invalid_params") => {
            Err(TOO_OLD.into())
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn reason(error: &crate::Error) -> String {
    match error.downcast_ref::<RpcError>() {
        Some(error) if !error.message.is_empty() => one_line(&error.message),
        _ => one_line(&error.to_string()),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn age_label(age: Duration) -> String {
    let seconds = age.as_secs();
    for (size, unit) in [(86_400, "d"), (3_600, "h")] {
        if seconds.is_multiple_of(size) {
            return format!("{}{unit}", seconds / size);
        }
    }
    format!("{}m", seconds / 60)
}

fn one_line(text: &str) -> String {
    safe(text).replace(['\n', '\t'], " ")
}
