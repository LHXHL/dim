use dim_agent_types::grant::{GrantKind, GrantMode, WorkspaceGrant};
use serde::Deserialize;
use serde_json::json;

use super::Groups;
use crate::client::Client;
use crate::model::session::{
    ActionKind, ManagementAction, ManagementEntry, ManagementView, RemoveVerb,
};
use crate::ui::i18n::{t, tf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantsReply {
    grants: Vec<WorkspaceGrant>,
}

pub enum Answer {
    Grants {
        grants: Vec<WorkspaceGrant>,
        note: Option<String>,
    },
}

pub enum Failure {
    Refused(String),
}

pub async fn apply(
    client: &mut Client,
    action: &ManagementAction,
    workspace: &str,
) -> Result<Answer, Failure> {
    match action {
        ManagementAction::List | ManagementAction::Reload => read(client, workspace).await,
        ManagementAction::Remove { id, .. } => remove(client, workspace, id).await,
        ManagementAction::Add { .. }
        | ManagementAction::Toggle { .. }
        | ManagementAction::Save { .. }
        | ManagementAction::Run { .. }
        | ManagementAction::Inspect { .. } => Err(Failure::Refused(
            "A workspace grant has no such action.".to_owned(),
        )),
    }
}

async fn list_grants(client: &mut Client, workspace: &str) -> Result<Vec<WorkspaceGrant>, Failure> {
    let reply: GrantsReply = client
        .typed(
            "workspace.grants.list",
            json!({ "workspaceRoot": workspace }),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    Ok(reply.grants)
}

async fn read(client: &mut Client, workspace: &str) -> Result<Answer, Failure> {
    let grants = list_grants(client, workspace).await?;
    Ok(Answer::Grants { grants, note: None })
}

async fn remove(client: &mut Client, workspace: &str, id: &str) -> Result<Answer, Failure> {
    client
        .rpc(
            "workspace.grants.remove",
            json!({
                "workspaceRoot": workspace,
                "path": id,
            }),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let grants = list_grants(client, workspace).await?;
    Ok(Answer::Grants {
        grants,
        note: Some(tf("Grant removed: {path}.", &[("path", id)])),
    })
}

pub(super) fn view(grants: &[WorkspaceGrant], actions: &[ActionKind]) -> ManagementView {
    let mut groups = Groups::default();
    for grant in grants {
        let path = grant.path.to_string_lossy().into_owned();
        let mode = match grant.mode {
            GrantMode::Read => "read",
            GrantMode::Write => "write",
        };
        let kind = match grant.kind {
            GrantKind::File => "file",
            GrantKind::Dir => "dir",
        };
        groups.push(
            t("workspace"),
            ManagementEntry {
                id: path.clone(),
                source: None,
                label: format!("[{mode} {kind}] {path}"),
                detail: vec![
                    tf("Path: {path}", &[("path", &path)]),
                    tf("Access: {mode} ({kind})", &[("mode", mode), ("kind", kind)]),
                    t("Applies to all sessions in this workspace.").to_owned(),
                ],
                enabled: None,
                states: Vec::new(),
                actions: super::entry_kinds(actions),
                remove_verb: RemoveVerb::Remove,
                document: None,
                run: None,
            },
        );
    }
    ManagementView {
        title: None,
        revision: None,
        document: None,
        create: None,
        actions: super::area_kinds(actions),
        groups: groups.into_vec(),
        issues: Vec::new(),
    }
}
