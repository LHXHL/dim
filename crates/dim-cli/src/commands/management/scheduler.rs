use dim_agent_types::DEFAULT_BRANCH_ID;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::Groups;
use crate::client::Client;
use crate::model::session::{
    ActionKind, EntryDocument, EntryState, ManagementAction, ManagementDetail, ManagementEntry,
    ManagementView, RemoveVerb,
};
use crate::ui::i18n::{t, tf};

const RECENT_RUNS: u32 = 20;

const EDITABLE: &[&str] = &["name", "schedule", "prompt", "target", "enabled"];

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub jobs: Vec<Job>,
}

#[derive(Debug, Deserialize)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub schedule: Schedule,
    pub enabled: bool,
    pub revision: i64,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub disabled_reason: Option<DisabledReason>,
    #[serde(default)]
    pub next_window: Option<String>,
    #[serde(default)]
    pub schedule_error: Option<String>,
    #[serde(default)]
    pub last_run: Option<Run>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl Job {
    pub fn document(&self) -> Value {
        let mut document = Map::new();
        for key in EDITABLE {
            let value = match *key {
                "name" => json!(self.name),
                "schedule" => schedule_value(&self.schedule),
                "enabled" => json!(self.enabled),
                "target" => match &self.target {
                    Some(target) => target.value(),
                    None => continue,
                },
                other => match self.fields.get(other) {
                    Some(value) => value.clone(),
                    None => continue,
                },
            };
            document.insert((*key).to_owned(), value);
        }
        Value::Object(document)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Schedule {
    Every {
        every_minutes: u64,
    },
    At {
        at: String,
    },
    Cron {
        cron: String,
        #[serde(default)]
        tz: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Session {
        session_id: String,
        #[serde(default = "default_branch")]
        branch_id: String,
        #[serde(default)]
        input_mode: InputMode,
    },
    Launch {
        cwd: String,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        policy: Option<String>,
        #[serde(default = "default_max_run_minutes")]
        max_run_minutes: u64,
    },
}

fn default_branch() -> String {
    DEFAULT_BRANCH_ID.to_owned()
}

fn default_max_run_minutes() -> u64 {
    60
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputMode {
    #[default]
    Queue,
    Steer,
    Append,
}

impl InputMode {
    fn name(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
            Self::Append => "append",
        }
    }
}

impl Target {
    pub fn value(&self) -> Value {
        match self {
            Self::Session {
                session_id,
                branch_id,
                input_mode,
            } => json!({
                "kind": "session",
                "session_id": session_id,
                "branch_id": branch_id,
                "input_mode": input_mode.name(),
            }),
            Self::Launch {
                cwd,
                agent_id,
                policy,
                max_run_minutes,
            } => {
                let mut value = json!({
                    "kind": "launch",
                    "cwd": cwd,
                    "max_run_minutes": max_run_minutes,
                });
                if let Some(agent) = agent_id {
                    value["agent_id"] = json!(agent);
                }
                if let Some(policy) = policy {
                    value["policy"] = json!(policy);
                }
                value
            }
        }
    }

    pub fn column(&self) -> String {
        match self {
            Self::Session {
                session_id,
                branch_id,
                input_mode,
            } => format!("session {session_id} {branch_id} {}", input_mode.name()),
            Self::Launch { cwd, .. } => format!("launch {cwd}"),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Session {
                session_id,
                branch_id,
                input_mode,
            } => tf(
                "Delivers to Session {session} branch {branch} ({mode}).",
                &[
                    ("session", session_id),
                    ("branch", branch_id),
                    ("mode", input_mode.name()),
                ],
            ),
            Self::Launch { cwd, .. } => tf("Launches a new Session in {cwd}.", &[("cwd", cwd)]),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DisabledReason {
    pub code: String,
    pub at: String,
}

#[derive(Debug, Deserialize)]
pub struct Run {
    pub state: String,
    pub created_at: String,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub detail: String,
}

impl Run {
    pub fn instant(&self) -> &str {
        self.ended_at.as_deref().unwrap_or(&self.created_at)
    }

    pub fn outcome(&self) -> String {
        if self.detail.is_empty() {
            self.state.clone()
        } else {
            format!("{} ({})", self.state, self.detail)
        }
    }
}

#[derive(Debug, Deserialize)]
struct Runs {
    runs: Vec<Run>,
}

#[derive(Debug, Deserialize)]
struct Saved {
    job: SavedJob,
}

#[derive(Debug, Deserialize)]
struct SavedJob {
    name: String,
}

pub enum Failure {
    Conflict {
        message: String,
        catalog: Result<Box<Catalog>, String>,
    },
    ReadFailed {
        note: Option<String>,
        error: String,
    },
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { message, catalog } => match catalog {
                Ok(_) => formatter.write_str(message),
                Err(error) => write!(formatter, "{message} {error}"),
            },
            Self::ReadFailed { error: message, .. } | Self::Refused(message) => {
                formatter.write_str(message)
            }
        }
    }
}

pub enum Answer {
    Jobs {
        catalog: Catalog,
        note: Option<String>,
    },
    Detail(ManagementDetail),
}

enum Answered {
    Nothing,
    Created(String),
    Run { id: String, run: Run },
}

pub async fn apply(client: &mut Client, action: &ManagementAction) -> Result<Answer, Failure> {
    let answered = match action {
        ManagementAction::List | ManagementAction::Reload => Answered::Nothing,
        ManagementAction::Toggle { id, enabled, .. } => {
            let written = client
                .rpc(
                    "schedule.set_enabled",
                    json!({"job_id": id, "enabled": enabled}),
                )
                .await;
            if let Err(error) = written {
                return Err(conflict(client, &error, ConflictKind::Job).await);
            }
            Answered::Nothing
        }
        ManagementAction::Add { document } => {
            let saved = client.rpc("schedule.save", json!({"job": document})).await;
            let saved = match saved {
                Ok(saved) => saved,
                Err(error) => return Err(conflict(client, &error, ConflictKind::Create).await),
            };
            let saved: Saved =
                serde_json::from_value(saved).map_err(|error| Failure::ReadFailed {
                    note: None,
                    error: format!("schedule.save: {error}"),
                })?;
            Answered::Created(saved.job.name)
        }
        ManagementAction::Save {
            id,
            expected_revision,
            document,
            ..
        } => {
            let Some(id) = id else {
                return Err(Failure::Refused(
                    t("The Scheduler has no area document.").to_owned(),
                ));
            };
            save(client, id, expected_revision, document).await?
        }
        ManagementAction::Remove { id, .. } => {
            let deleted = client.rpc("schedule.delete", json!({"job_id": id})).await;
            if let Err(error) = deleted {
                return Err(conflict(client, &error, ConflictKind::Remove).await);
            }
            Answered::Nothing
        }
        ManagementAction::Run { id, document, .. } => {
            if document.is_some() {
                return Err(Failure::Refused(
                    t("A scheduled job's run takes no input document.").to_owned(),
                ));
            }
            let run = client
                .rpc("schedule.run_now", json!({"job_id": id}))
                .await
                .map_err(|error| Failure::Refused(error.to_string()))?;
            let run: Run = serde_json::from_value(run).map_err(|error| Failure::ReadFailed {
                note: None,
                error: format!("schedule.run_now: {error}"),
            })?;
            Answered::Run {
                id: id.clone(),
                run,
            }
        }
        ManagementAction::Inspect { id, .. } => return detail(client, id).await,
    };
    let applied = !matches!(action, ManagementAction::List | ManagementAction::Reload);
    let catalog = match catalog(client).await {
        Ok(catalog) => catalog,
        Err(error) if applied => {
            let note = match &answered {
                Answered::Nothing => None,
                Answered::Created(name) => Some(tf("Added {name}.", &[("name", name)])),
                Answered::Run { id, run } => Some(run_note(id, run)),
            };
            return Err(Failure::ReadFailed { note, error });
        }
        Err(error) => return Err(Failure::Refused(error)),
    };
    let note = match &answered {
        Answered::Nothing => None,
        Answered::Created(name) => Some(tf("Added {name}.", &[("name", name)])),
        Answered::Run { id, run } => Some(run_note(&label(&catalog, id), run)),
    };
    Ok(Answer::Jobs { catalog, note })
}

async fn save(
    client: &mut Client,
    id: &str,
    expected_revision: &str,
    document: &Value,
) -> Result<Answered, Failure> {
    let catalog = catalog(client).await.map_err(Failure::Refused)?;
    let Some(job) = catalog.jobs.iter().find(|job| job.id == id) else {
        return Err(Failure::Refused(
            t("No scheduled job has that id.").to_owned(),
        ));
    };
    if job.revision.to_string() != expected_revision {
        return Err(Failure::Conflict {
            message: t(conflict_message(ConflictKind::Job)).to_owned(),
            catalog: Ok(Box::new(catalog)),
        });
    }
    let Some(draft) = document.as_object() else {
        return Err(Failure::Refused(
            "schedule.save: the document is not an object.".to_owned(),
        ));
    };
    let stored = job.document();
    let stored = stored.as_object().expect("a job document is an object");
    let mut patch = Map::new();
    for key in EDITABLE {
        match draft.get(*key) {
            Some(value) => {
                if stored.get(*key) != Some(value) {
                    patch.insert((*key).to_owned(), value.clone());
                }
            }
            None if stored.contains_key(*key) => {
                return Err(Failure::Refused(tf(
                    "The document deleted {field}, which the owner cannot clear; nothing was written.",
                    &[("field", key)],
                )));
            }
            None => {}
        }
    }
    if patch.is_empty() {
        return Err(Failure::Refused(
            t("The document changes no field; nothing was written.").to_owned(),
        ));
    }
    patch.insert("id".to_owned(), json!(id));
    let written = client
        .rpc(
            "schedule.save",
            json!({"job": patch, "revision": job.revision}),
        )
        .await;
    if let Err(error) = written {
        return Err(conflict(client, &error, ConflictKind::Job).await);
    }
    Ok(Answered::Nothing)
}

#[derive(Clone, Copy)]
enum ConflictKind {
    Job,
    Create,
    Remove,
}

fn conflict_message(kind: ConflictKind) -> &'static str {
    match kind {
        ConflictKind::Job => "The job changed since it was read; nothing was written.",
        ConflictKind::Create => "The jobs changed since they were read; nothing was written.",
        ConflictKind::Remove => "The job changed since it was read; nothing was removed.",
    }
}

async fn conflict(client: &mut Client, error: &crate::Error, kind: ConflictKind) -> Failure {
    if crate::client::app_error(error) != Some("schedule_conflict") {
        return Failure::Refused(error.to_string());
    }
    Failure::Conflict {
        message: t(conflict_message(kind)).to_owned(),
        catalog: catalog(client).await.map(Box::new),
    }
}

async fn detail(client: &mut Client, id: &str) -> Result<Answer, Failure> {
    let catalog = catalog(client).await.map_err(Failure::Refused)?;
    let job = catalog
        .jobs
        .iter()
        .find(|job| job.id == id)
        .ok_or_else(|| Failure::Refused(t("No scheduled job has that id.").to_owned()))?;
    let runs: Runs = client
        .typed(
            "schedule.history",
            json!({"job_id": id, "limit": RECENT_RUNS}),
        )
        .await
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let lines = if runs.runs.is_empty() {
        vec![t("No run yet.").to_owned()]
    } else {
        runs.runs
            .iter()
            .map(|run| format!("{}  {}", run.instant(), run.outcome()))
            .collect()
    };
    Ok(Answer::Detail(ManagementDetail {
        title: tf("Recent runs of {name}", &[("name", &job.name)]),
        lines,
    }))
}

pub async fn catalog(client: &mut Client) -> Result<Catalog, String> {
    client
        .typed("schedule.list", json!({}))
        .await
        .map_err(|error| error.to_string())
}

pub(super) fn view(
    catalog: &Catalog,
    available: &[ActionKind],
    cwd: Option<&str>,
) -> ManagementView {
    let mut groups = Groups::default();
    for job in &catalog.jobs {
        let mut states = Vec::new();
        if job.schedule_error.is_some() {
            states.push(EntryState::Invalid);
        }
        groups.push(
            t("jobs"),
            ManagementEntry {
                id: job.id.clone(),
                source: None,
                label: job.name.clone(),
                detail: detail_lines(job),
                enabled: Some(job.enabled),
                states,
                actions: super::entry_kinds(available),
                remove_verb: RemoveVerb::Remove,
                document: Some(EntryDocument {
                    revision: job.revision.to_string(),
                    document: job.document(),
                }),
                run: None,
            },
        );
    }
    ManagementView {
        title: None,
        revision: None,
        document: None,
        create: cwd.map(create),
        actions: super::area_kinds(available),
        groups: groups.into_vec(),
        issues: Vec::new(),
    }
}

fn detail_lines(job: &Job) -> Vec<String> {
    let mut lines = vec![schedule_text(&job.schedule)];
    match &job.next_window {
        Some(instant) => lines.push(tf("Next run {instant}.", &[("instant", instant)])),
        None => lines.push(t("No next run.").to_owned()),
    }
    match &job.last_run {
        Some(run) => lines.push(tf(
            "Last run {outcome} at {instant}.",
            &[("outcome", &run.outcome()), ("instant", run.instant())],
        )),
        None => lines.push(t("No run yet.").to_owned()),
    }
    if let Some(target) = &job.target {
        lines.push(target.text());
    }
    if let Some(reason) = &job.disabled_reason {
        lines.push(tf(
            "Disabled: {code} at {instant}.",
            &[("code", &reason.code), ("instant", &reason.at)],
        ));
    }
    if let Some(error) = &job.schedule_error {
        lines.push(error.clone());
    }
    lines
}

pub fn schedule_text(schedule: &Schedule) -> String {
    match schedule {
        Schedule::Every { every_minutes } => tf(
            "every {minutes} minutes",
            &[("minutes", &every_minutes.to_string())],
        ),
        Schedule::At { at } => tf("at {instant}", &[("instant", at)]),
        Schedule::Cron {
            cron,
            tz: Some(zone),
        } => tf(
            "cron {expression} in {zone}",
            &[("expression", cron), ("zone", zone)],
        ),
        Schedule::Cron { cron, tz: None } => tf("cron {expression}", &[("expression", cron)]),
    }
}

fn schedule_value(schedule: &Schedule) -> Value {
    match schedule {
        Schedule::Every { every_minutes } => json!({"every_minutes": every_minutes}),
        Schedule::At { at } => json!({"at": at}),
        Schedule::Cron {
            cron,
            tz: Some(zone),
        } => json!({"cron": cron, "tz": zone}),
        Schedule::Cron { cron, tz: None } => json!({"cron": cron}),
    }
}

fn run_note(name: &str, run: &Run) -> String {
    tf(
        "Run {name}: {outcome}.",
        &[("name", name), ("outcome", &run.outcome())],
    )
}

fn label(catalog: &Catalog, id: &str) -> String {
    catalog
        .jobs
        .iter()
        .find(|job| job.id == id)
        .map(|job| job.name.clone())
        .unwrap_or_else(|| id.to_owned())
}

fn create(cwd: &str) -> Value {
    json!({
        "name": "example",
        "schedule": {"every_minutes": 60},
        "prompt": "Summarize what changed in this workspace today.",
        "target": {"kind": "launch", "cwd": cwd, "max_run_minutes": 60},
    })
}
