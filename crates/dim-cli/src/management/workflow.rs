//! The Workflow area: its saved scripts and the kinds the client can do on
//! them (`workflow.list`, `workflow.save`, `workflow.enable`,
//! `workflow.start`, `workflow.status` and `workflow.control`).
//!
//! A script is one `.js` file: a user script is enabled by its file, a project
//! script only after the workspace enables it. The owner parses and validates
//! every script at the write boundary, so this adapter sends the text and the
//! name it was asked for and never reads a definition itself.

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

/// One saved script as `workflow.list` reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    pub name: String,
    /// `user` or `project`.
    pub source: String,
    pub enabled: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub phases: Vec<String>,
    /// Why the owner cannot read the script as a definition.
    #[serde(default)]
    pub problem: Option<Problem>,
}

/// Why one saved script is not a usable definition.
#[derive(Debug, Clone, Deserialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

/// The `workflow.list` reply: the scripts of the user source and of this
/// workspace's project source.
#[derive(Debug, Deserialize)]
struct Catalog {
    #[serde(default)]
    scripts: Vec<Entry>,
}

/// The scripts as their owner reports them.
pub struct Listing {
    pub entries: Vec<Entry>,
}

impl Listing {
    /// The entry `id` names: one of the panel's ids (`user:<name>`,
    /// `project:<name>`), or a bare name.
    ///
    /// A bare name prefers a user script, then the workspace's project script,
    /// and an enabled entry first, which is the order the owner starts them in.
    pub fn find(&self, id: &str) -> Option<&Entry> {
        named(&self.entries, id)
    }
}

/// Why a Workflow action did not produce a view.
pub enum Failure {
    /// The action was applied and the read that follows failed.
    ReadFailed { note: Option<String>, error: String },
    /// The daemon or the owner refused it: nothing was written.
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadFailed { error, .. } | Self::Refused(error) => formatter.write_str(error),
        }
    }
}

/// What a Workflow action came to.
pub enum Answer {
    /// The scripts after the action, and what the owner answered when that is
    /// more than the list.
    Scripts {
        listing: Listing,
        note: Option<String>,
    },
    /// An inspect: one script's detail, not a view.
    Detail(ManagementDetail),
}

/// One run as the recent-run index lists it.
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
    /// When the run ended, or when it was created while it still runs.
    fn instant(&self) -> &str {
        self.ended_at.as_deref().unwrap_or(&self.created_at)
    }
}

/// `workflow.status` without a run id: the recent runs the index holds.
#[derive(Debug, Deserialize)]
struct Recent {
    #[serde(default)]
    runs: Vec<Run>,
}

/// How many recent runs an inspect lists.
const RECENT_RUNS: usize = 10;

/// Performs `action`, then reads the area back as its owner reports it.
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
        // `management::supported` refuses a kind this area does not offer
        // before the adapter runs.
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

/// The scripts as their owner reports them.
pub async fn read(client: &mut Client, cwd: &str) -> Result<Listing, String> {
    let catalog: Catalog = client
        .typed("workflow.list", json!({"cwd": cwd}))
        .await
        .map_err(|error| error.to_string())?;
    Ok(Listing {
        entries: catalog.scripts,
    })
}

/// Enables or disables the project script `id` names in this workspace.
async fn toggle(client: &mut Client, id: &str, enabled: bool, cwd: &str) -> Result<(), Failure> {
    let name = id.trim_prefix("project:");
    // The CLI's name is typed, so it is checked against the owner's list
    // rather than trusted.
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

/// Creates a script from the add document `{source, name, script}`.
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

/// Replaces the script `id` names from a document `{script}`.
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

/// Writes one script through `workflow.save` and answers the name it saved.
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

/// What `workflow.save` answers.
#[derive(Debug, Deserialize)]
struct Saved {
    name: String,
}

/// What `workflow.start` answers.
#[derive(Debug, Deserialize)]
struct Started {
    run_id: String,
}

/// The entry `id` names: `source:name`, or a bare name in the owner's start
/// order (an enabled user script, a user script, an enabled project script,
/// a project script).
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

/// Why `id` names no script.
fn not_found(id: &str) -> Failure {
    let name = id.rsplit(':').next().unwrap_or(id);
    Failure::Refused(format!("No workflow script is named {name}."))
}

/// Starts the script `id` names with `args`, and answers the name and the run
/// the owner started.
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
    // A panel start reports to the Session's line, which is how `/tasks` finds
    // the run; the command line has no Session and reports nowhere.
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

/// One script's recent runs, or its detail when the owner lists none.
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

/// The scripts as entries, with the kinds the daemon can serve.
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

/// The id a panel action carries back: the source and the name.
fn id_of(entry: &Entry) -> String {
    format!("{}:{}", entry.source, entry.name)
}

/// The kinds one entry offers before the daemon's advertisement is applied:
/// an invalid script never starts, and a project script starts only after it
/// is enabled.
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

/// What a script says about itself: its description, the phases it declares,
/// where it is saved and why it cannot be run.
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

/// Where a project script is saved: the fixed project layout of
/// `docs/design/plugins/Workflow.md` §4.
pub fn project_path(cwd: &Path, name: &str) -> PathBuf {
    cwd.join(".dimcode")
        .join("workflows")
        .join(format!("{name}.js"))
}

/// Where a user script is saved under the product home.
pub fn user_path(home: &Path, name: &str) -> PathBuf {
    home.join("workflow")
        .join("scripts")
        .join(format!("{name}.js"))
}

/// The add document: a new script in the user source, with the metadata an
/// author starts from.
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

    /// A project script is toggleable in every state, starts only when it is
    /// valid and enabled, and an invalid script is never started.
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

    /// A bare name prefers the user script, then the workspace's project one.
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
