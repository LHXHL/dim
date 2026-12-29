use serde::Deserialize;
use serde_json::{Value, json};

use super::Groups;
use crate::client::Client;
use crate::model::session::{
    ActionKind, EntryState, ManagementAction, ManagementEntry, ManagementView, RemoveVerb,
};
use crate::ui::i18n::{t, tf};

pub const PROJECT: &str = "project";

fn default_hook_kind() -> String {
    "command".to_owned()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TruncationEvent {
    pub source: String,
    pub event: String,
    pub bytes: usize,
    pub limit_bytes: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TruncationSummary {
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub last: Option<TruncationEvent>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub user_revision: String,
    #[serde(default)]
    pub user_document: Option<Value>,
    pub projects_revision: String,
    #[serde(default)]
    pub disable_all_hooks: bool,
    pub sources: Vec<Source>,
    pub hooks: Vec<Hook>,
    #[serde(default)]
    pub truncations: Option<TruncationSummary>,
}

#[derive(Debug, Deserialize)]
pub struct Source {
    pub source: String,
    pub path: Option<String>,
    pub enabled: bool,
    pub state: String,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hook {
    pub source: String,
    pub event: String,
    pub matcher: Option<String>,
    #[serde(default = "default_hook_kind")]
    pub kind: String,
    pub command: Option<String>,
    pub timeout: u64,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    pub on_failure: String,
    pub r#async: bool,
    pub state: String,
}

pub enum Failure {
    Conflict {
        message: String,
        catalog: Result<Box<Catalog>, String>,
    },
    ReadFailed(String),
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { message, catalog } => match catalog {
                Ok(_) => formatter.write_str(message),
                Err(error) => write!(formatter, "{message} {error}"),
            },
            Self::ReadFailed(message) | Self::Refused(message) => formatter.write_str(message),
        }
    }
}

async fn conflict(client: &mut Client, cwd: &str, message: &'static str) -> Failure {
    Failure::Conflict {
        message: t(message).to_owned(),
        catalog: catalog(client, cwd).await.map(Box::new),
    }
}

pub async fn apply(
    client: &mut Client,
    action: &ManagementAction,
    cwd: &str,
) -> Result<Catalog, Failure> {
    let mut applied = false;
    match action {
        ManagementAction::List | ManagementAction::Reload => {}
        ManagementAction::Toggle { id, enabled, .. } => {
            if id != PROJECT {
                return Err(Failure::Refused(format!(
                    "Only this workspace's {PROJECT} hooks can be turned on or off here."
                )));
            }
            let current = catalog(client, cwd).await.map_err(Failure::Refused)?;
            let toggled = client
                .rpc(
                    "hooks.set_enabled",
                    json!({
                        "cwd": cwd,
                        "enabled": enabled,
                        "expectedRevision": current.projects_revision,
                    }),
                )
                .await;
            if let Err(error) = toggled {
                if crate::client::app_error(&error) != Some("hooks_conflict") {
                    return Err(Failure::Refused(error.to_string()));
                }
                return Err(
                    conflict(
                        client,
                        cwd,
                        "This workspace's hook settings changed since they were read; nothing was written.",
                    )
                    .await,
                );
            }
            applied = true;
        }
        ManagementAction::Save {
            expected_revision,
            document,
            ..
        } => {
            let saved = client
                .rpc(
                    "hooks.save",
                    json!({"expectedRevision": expected_revision, "document": document}),
                )
                .await;
            if let Err(error) = saved {
                if crate::client::app_error(&error) != Some("hooks_conflict") {
                    return Err(Failure::Refused(error.to_string()));
                }
                return Err(conflict(
                    client,
                    cwd,
                    "The user document changed since it was read; nothing was written.",
                )
                .await);
            }
            applied = true;
        }
        _ => {}
    }
    catalog(client, cwd).await.map_err(|error| {
        if applied {
            Failure::ReadFailed(error)
        } else {
            Failure::Refused(error)
        }
    })
}

pub async fn catalog(client: &mut Client, cwd: &str) -> Result<Catalog, String> {
    client
        .typed("hooks.catalog", json!({"cwd": cwd}))
        .await
        .map_err(|error| error.to_string())
}

pub(super) fn view(catalog: &Catalog, available: &[ActionKind]) -> ManagementView {
    let mut groups = Groups::default();
    for source in &catalog.sources {
        let offered: &[ActionKind] = match source.source.as_str() {
            "user" if catalog.user_document.is_some() => &[ActionKind::Edit],
            PROJECT => &[ActionKind::Toggle],
            _ => &[],
        };
        let mut states = Vec::new();
        if source.state == "invalid" {
            states.push(EntryState::Invalid);
        }
        if !matches!(source.source.as_str(), "user" | PROJECT) {
            states.push(EntryState::ReadOnly);
        }
        groups.push(
            t("sources"),
            ManagementEntry {
                id: source.source.clone(),
                source: None,
                label: source.source.clone(),
                detail: detail(source),
                enabled: Some(source.enabled),
                states,
                actions: offered
                    .iter()
                    .filter(|kind| available.contains(kind))
                    .copied()
                    .collect(),
                remove_verb: RemoveVerb::Remove,
                document: None,
                run: None,
            },
        );
    }
    let mut issues = Vec::new();
    if catalog.disable_all_hooks {
        issues.push(t("The user document turns every hook off (disableAllHooks).").to_owned());
    }
    ManagementView {
        title: None,
        revision: Some(catalog.user_revision.clone()),
        document: catalog.user_document.clone(),
        create: None,
        actions: super::area_kinds(available),
        groups: groups.into_vec(),
        issues,
    }
}

pub fn state_line(source: &Source) -> Option<String> {
    match (source.state.as_str(), source.path.as_deref()) {
        ("ok", _) => None,
        ("missing", Some(_)) => Some(t("There is no hooks file there.").to_owned()),
        (state, _) => Some(match source.message.as_deref() {
            Some(message) => format!("{state}: {message}"),
            None => state.to_owned(),
        }),
    }
}

fn detail(source: &Source) -> Vec<String> {
    let mut lines = Vec::new();
    match source.source.as_str() {
        "user" => lines.push(t("The user's own document; always in effect.").to_owned()),
        PROJECT => lines.extend(source.path.iter().cloned()),
        _ => {
            let plugin = source.source.trim_start_matches("plugin:");
            lines.push(tf("Owned by plugin {plugin}.", &[("plugin", plugin)]));
        }
    }
    lines.extend(state_line(source));
    lines
}
