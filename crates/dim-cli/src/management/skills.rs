use serde::Deserialize;
use serde_json::json;

use super::Groups;
use crate::client::Client;
use crate::model::session::{
    ActionKind, Entry, EntryState, ManagementAction, ManagementEntry, ManagementView, RemoveVerb,
};
use crate::ui::i18n::t;

#[derive(Debug, Deserialize)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub entries: Vec<Entry>,
    pub issues: Vec<Issue>,
}

pub enum Outcome {
    Catalog(Catalog),
    ReadFailed(String),
    Refused(String),
}

pub async fn apply(client: &mut Client, action: &ManagementAction, cwd: &str) -> Outcome {
    let params = json!({"cwd": cwd});
    let applied = match action {
        ManagementAction::List | ManagementAction::Inspect { .. } => false,
        ManagementAction::Reload => {
            if let Err(error) = client.rpc("skills.refresh", params.clone()).await {
                return Outcome::Refused(error.to_string());
            }
            true
        }
        ManagementAction::Toggle { id, enabled, .. } => {
            let mut params = params;
            params["id"] = json!(id);
            params["enabled"] = json!(enabled);
            if let Err(error) = client.rpc("skills.set_enabled", params).await {
                return Outcome::Refused(error.to_string());
            }
            true
        }
        ManagementAction::Save { .. }
        | ManagementAction::Add { .. }
        | ManagementAction::Remove { .. }
        | ManagementAction::Run { .. } => false,
    };
    match catalog(client, cwd).await {
        Ok(catalog) => Outcome::Catalog(catalog),
        Err(error) if applied => Outcome::ReadFailed(error.to_string()),
        Err(error) => Outcome::Refused(error.to_string()),
    }
}

pub async fn catalog(client: &mut Client, cwd: &str) -> crate::Result<Catalog> {
    client.typed("skills.catalog", json!({"cwd": cwd})).await
}

pub(super) fn view(catalog: &Catalog, actions: &[ActionKind]) -> ManagementView {
    let mut groups = Groups::default();
    for entry in &catalog.entries {
        let mut states = Vec::new();
        if let Some(by) = &entry.shadowed_by {
            states.push(EntryState::Shadowed { by: by.clone() });
        }
        let mut actions = super::entry_kinds(actions);
        if entry.can_use() {
            actions.push(ActionKind::UseSkill);
        }
        groups.push(
            entry.source.as_deref().unwrap_or(t("skills")),
            ManagementEntry {
                id: entry.id.clone(),
                source: None,
                label: entry.name.clone(),
                detail: [entry.description.clone(), entry.file_path.clone()].to_vec(),
                enabled: Some(entry.enabled),
                states,
                actions,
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
        issues: catalog
            .issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect(),
    }
}
