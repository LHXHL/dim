use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use super::Groups;
use crate::client::Client;
use crate::model::session::{
    ActionKind, EntryState, ManagementAction, ManagementDetail, ManagementEntry, ManagementView,
    RemoveVerb,
};
use crate::ui::i18n::{t, tf};

#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    pub name: String,
    pub source: String,
    pub enabled: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub phases: Vec<String>,
    #[serde(default)]
    pub problem: Option<Problem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct Catalog {
    #[serde(default)]
    scripts: Vec<Entry>,
}

pub struct Listing {
    pub entries: Vec<Entry>,
}

impl Listing {
    pub fn find(&self, id: &str) -> Option<&Entry> {
        named(&self.entries, id)
    }
}

pub enum Failure {
    ReadFailed { note: Option<String>, error: String },
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadFailed { error, .. } | Self::Refused(error) => formatter.write_str(error),
        }
    }
}

pub enum Answer {
    Scripts {
        listing: Listing,
        note: Option<String>,
    },
    Detail(ManagementDetail),
}

#[derive(Debug, Deserialize)]
pub struct Run {
    pub run_id: String,
    pub name: String,
    pub state: String,
    pub created_at: String,
    #[serde(default)]
    pub ended_at: Option<String>,
}

impl Run {
    fn instant(&self) -> &str {
        self.ended_at.as_deref().unwrap_or(&self.created_at)
    }
}

#[derive(Debug, Deserialize)]
struct Recent {
    #[serde(default)]
    runs: Vec<Run>,
}

const RECENT_RUNS: usize = 10;

pub async fn apply(
    client: &mut Client,
    action: &ManagementAction,
    cwd: &str,
    line: Option<&super::SessionLine>,
) -> Result<Answer, Failure> {
    let mut note = None;
    match action {
        ManagementAction::List | ManagementAction::Reload => {}
        ManagementAction::Toggle { id, enabled, .. } => {
            toggle(client, id, *enabled, cwd).await?;
        }
        ManagementAction::Add { document } => {
            let (source, name) = add(client, document, cwd).await?;
            note = Some(if source == "project" {
                tf(
                    "Saved {name}. It stays disabled until you enable it.",
                    &[("name", &name)],
                )
            } else {
                tf("Saved {name}.", &[("name", &name)])
            });
        }
        ManagementAction::Save { id, document, .. } => {
            let Some(id) = id else {
                return Err(Failure::Refused(
                    "A workflow save names the script it replaces.".to_owned(),
                ));
            };
            save_document(client, id, document, cwd).await?;
        }
        ManagementAction::Run { id, document, .. } => {
            let (name, run_id) = start(client, id, document.as_ref(), cwd, line).await?;
            note = Some(tf(
                "Started {name}: {run_id}.",
                &[("name", &name), ("run_id", &run_id)],
            ));
        }
        ManagementAction::Inspect { id, .. } => return inspect(client, id, cwd).await,
        ManagementAction::Remove { .. } => {
            return Err(Failure::Refused(
                "The Workflow area has no such action.".to_owned(),
            ));
        }
    }
    let applied = !matches!(action, ManagementAction::List | ManagementAction::Reload);
    match read(client, cwd).await {
        Ok(listing) => Ok(Answer::Scripts { listing, note }),
        Err(error) if applied => Err(Failure::ReadFailed { note, error }),
        Err(error) => Err(Failure::Refused(error)),
    }
}

pub async fn read(client: &mut Client, cwd: &str) -> Result<Listing, String> {
    let catalog: Catalog = client
        .typed("workflow.list", json!({"cwd": cwd}))
        .await
        .map_err(|error| error.to_string())?;
    Ok(Listing {
        entries: catalog.scripts,
    })
}

async fn toggle(client: &mut Client, id: &str, enabled: bool, cwd: &str) -> Result<(), Failure> {
    let name = id.trim_prefix("project:");
    let entries = read(client, cwd).await.map_err(Failure::Refused)?.entries;
    if !entries
        .iter()
        .any(|entry| entry.source == "project" && entry.name == name)
    {
        return Err(Failure::Refused(format!(
            "No project script is named {name}."
        )));
    }
    client
        .rpc(
            "workflow.enable",
            json!({"cwd": cwd, "name": name, "enabled": enabled}),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    Ok(())
}

async fn add(client: &mut Client, input: &Value, cwd: &str) -> Result<(String, String), Failure> {
    let Some(object) = input.as_object() else {
        return Err(Failure::Refused(
            "A workflow script is saved as an object with a source, a name and its text."
                .to_owned(),
        ));
    };
    let source = match object.get("source").and_then(Value::as_str) {
        Some("project") => "project",
        Some("user") | None => "user",
        Some(_) => {
            return Err(Failure::Refused(
                "A script is saved to the user source or the project source.".to_owned(),
            ));
        }
    };
    let (Some(name), Some(script)) = (
        object.get("name").and_then(Value::as_str),
        object.get("script").and_then(Value::as_str),
    ) else {
        return Err(Failure::Refused(
            "A workflow script is saved with its name and its text.".to_owned(),
        ));
    };
    let saved = write_script(client, cwd, source, name, script, false).await?;
    Ok((source.to_owned(), saved))
}

async fn save_document(
    client: &mut Client,
    id: &str,
    document: &Value,
    cwd: &str,
) -> Result<String, Failure> {
    let Some(script) = document.get("script").and_then(Value::as_str) else {
        return Err(Failure::Refused(
            "A workflow script is saved with its text.".to_owned(),
        ));
    };
    let entries = read(client, cwd).await.map_err(Failure::Refused)?.entries;
    let entry = named(&entries, id).ok_or_else(|| not_found(id))?;
    let (source, name) = (entry.source.clone(), entry.name.clone());
    write_script(client, cwd, &source, &name, script, true).await
}

pub async fn write_script(
    client: &mut Client,
    cwd: &str,
    source: &str,
    name: &str,
    script: &str,
    overwrite: bool,
) -> Result<String, Failure> {
    let mut request = json!({
        "source": source,
        "name": name,
        "script": script,
        "overwrite": overwrite,
    });
    if source == "project" {
        request["cwd"] = json!(cwd);
    }
    let saved: Saved = client
        .typed("workflow.save", request)
        .await
        .map_err(|error| Failure::Refused(format!("workflow.save: {error}")))?;
    Ok(saved.name)
}

#[derive(Debug, Deserialize)]
struct Saved {
    name: String,
}

#[derive(Debug, Deserialize)]
struct Started {
    run_id: String,
}

fn named<'a>(entries: &'a [Entry], id: &str) -> Option<&'a Entry> {
    let find = |source: &str, name: &str, enabled: Option<bool>| {
        entries.iter().find(|entry| {
            entry.source == source
                && entry.name == name
                && enabled.is_none_or(|enabled| entry.enabled == enabled)
        })
    };
    if let Some((source, name)) = id.split_once(':') {
        return find(source, name, None);
    }
    [
        ("user", true),
        ("user", false),
        ("project", true),
        ("project", false),
    ]
    .into_iter()
    .find_map(|(source, enabled)| find(source, id, Some(enabled)))
}

fn not_found(id: &str) -> Failure {
    let name = id.rsplit(':').next().unwrap_or(id);
    Failure::Refused(format!("No workflow script is named {name}."))
}

async fn start(
    client: &mut Client,
    id: &str,
    args: Option<&Value>,
    cwd: &str,
    line: Option<&super::SessionLine>,
) -> Result<(String, String), Failure> {
    let entries = read(client, cwd).await.map_err(Failure::Refused)?.entries;
    let entry = named(&entries, id).ok_or_else(|| not_found(id))?;
    let mut request = json!({
        "name": entry.name,
        "source": entry.source,
        "cwd": cwd,
        "args": args.cloned().unwrap_or_else(|| json!({})),
    });
    if let Some(line) = line {
        request["report_to"] = json!({
            "session_id": line.session_id,
            "branch_id": line.branch_id,
        });
    }
    let started: Started = client
        .typed("workflow.start", request)
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    Ok((entry.name.clone(), started.run_id))
}

async fn inspect(client: &mut Client, id: &str, cwd: &str) -> Result<Answer, Failure> {
    let entries = read(client, cwd).await.map_err(Failure::Refused)?.entries;
    let entry = named(&entries, id).ok_or_else(|| not_found(id))?;
    let recent: Recent = client
        .typed("workflow.status", json!({}))
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let mut runs: Vec<Run> = recent
        .runs
        .into_iter()
        .filter(|run| run.name == entry.name)
        .collect();
    runs.sort_by(|a, b| b.instant().cmp(a.instant()));
    runs.truncate(RECENT_RUNS);
    let mut lines = detail_lines(entry, Path::new(cwd));
    lines.push(t("Recent runs").to_owned());
    if runs.is_empty() {
        lines.push(t("No run yet.").to_owned());
    } else {
        lines.extend(
            runs.iter()
                .map(|run| format!("{}  {}  {}", run.instant(), run.state, run.run_id)),
        );
    }
    Ok(Answer::Detail(ManagementDetail {
        title: entry.name.clone(),
        lines,
    }))
}

pub(super) fn view(listing: &Listing, available: &[ActionKind], cwd: &str) -> ManagementView {
    let mut groups = Groups::default();
    for entry in &listing.entries {
        let mut states = Vec::new();
        if entry.problem.is_some() {
            states.push(EntryState::Invalid);
        }
        groups.push(
            &entry.source,
            ManagementEntry {
                id: id_of(entry),
                source: None,
                label: entry.name.clone(),
                detail: detail_lines(entry, Path::new(cwd)),
                enabled: Some(entry.enabled),
                states,
                actions: kinds(entry)
                    .iter()
                    .filter(|kind| available.contains(kind))
                    .copied()
                    .collect(),
                document: None,
                run: None,
                remove_verb: RemoveVerb::Remove,
            },
        );
    }
    ManagementView {
        title: None,
        revision: None,
        document: None,
        create: Some(create()),
        actions: super::area_kinds(available),
        groups: groups.into_vec(),
        issues: Vec::new(),
    }
}

fn id_of(entry: &Entry) -> String {
    format!("{}:{}", entry.source, entry.name)
}

fn kinds(entry: &Entry) -> &'static [ActionKind] {
    match (
        entry.source.as_str(),
        entry.problem.is_some(),
        entry.enabled,
    ) {
        ("user", false, _) => &[ActionKind::Run, ActionKind::Inspect],
        ("project", false, true) => &[ActionKind::Toggle, ActionKind::Run, ActionKind::Inspect],
        ("project", _, _) => &[ActionKind::Toggle, ActionKind::Inspect],
        _ => &[ActionKind::Inspect],
    }
}

fn detail_lines(entry: &Entry, cwd: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(description) = &entry.description
        && !description.is_empty()
    {
        lines.push(description.clone());
    }
    if let Some(when) = &entry.when_to_use
        && !when.is_empty()
    {
        lines.push(when.clone());
    }
    if !entry.phases.is_empty() {
        lines.push(entry.phases.join(", "));
    }
    match entry.source.as_str() {
        "project" => {
            lines.push(project_path(cwd, &entry.name).display().to_string());
            if !entry.enabled {
                lines.push(t("Starts only after you enable it.").to_owned());
            }
        }
        _ => lines.push(t("Saved in the user workflow source; always enabled.").to_owned()),
    }
    if let Some(problem) = &entry.problem {
        lines.push(format!("{}: {}", problem.code, problem.message));
    }
    lines
}

pub fn project_path(cwd: &Path, name: &str) -> PathBuf {
    cwd.join(".dimcode")
        .join("workflows")
        .join(format!("{name}.js"))
}

pub fn user_path(home: &Path, name: &str) -> PathBuf {
    home.join("workflow")
        .join("scripts")
        .join(format!("{name}.js"))
}

fn create() -> Value {
    json!({
        "source": "user",
        "name": "example",
        "script": "export const meta = {\n  \"schema\": \"dim.workflow/script/v1\",\n  \"name\": \"example\",\n  \"description\": \"Say what this workflow does.\",\n  \"phases\": [{ \"title\": \"Review\" }]\n};\n\nconst result = await workflow.stage({\n  prompt: `Review ${args.target}`,\n  label: \"review\",\n  phase: \"Review\"\n});\nreturn { result };\n"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: &str, enabled: bool, problem: bool) -> Entry {
        Entry {
            name: "review".into(),
            source: source.into(),
            enabled,
            description: None,
            when_to_use: None,
            phases: Vec::new(),
            problem: problem.then(|| Problem {
                code: "invalid_meta".into(),
                message: "the metadata is not JSON".into(),
            }),
        }
    }

    #[test]
    fn kinds_follow_validity_and_enablement() {
        assert_eq!(
            kinds(&entry("project", false, true)),
            &[ActionKind::Toggle, ActionKind::Inspect]
        );
        assert_eq!(
            kinds(&entry("project", true, false)),
            &[ActionKind::Toggle, ActionKind::Run, ActionKind::Inspect]
        );
        assert_eq!(kinds(&entry("user", false, true)), &[ActionKind::Inspect]);
        assert_eq!(
            kinds(&entry("user", true, false)),
            &[ActionKind::Run, ActionKind::Inspect]
        );
    }

    #[test]
    fn a_bare_name_prefers_the_user_script() {
        let listing = Listing {
            entries: vec![entry("project", true, false), entry("user", true, false)],
        };
        assert_eq!(
            listing.find("review").map(|entry| entry.source.as_str()),
            Some("user")
        );
        assert_eq!(
            listing
                .find("project:review")
                .map(|entry| entry.source.as_str()),
            Some("project")
        );
    }
}
