//! Shared public RPC product-event boundary.
pub use dim_client::wire::*;

use dim_agent_types::ToolResult;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Created {
    pub session_id: String,
    pub model: dim_agent_types::ModelId,
    /// The managed worktree this creation made, when the request asked for
    /// one (#1451); a daemon without `session.create.worktree` sends none.
    #[serde(default)]
    pub worktree: Option<CreatedWorktree>,
    /// The shaping floor's raise of the startup's auto-compaction window,
    /// when the creation's startup applied one (#2235).
    #[serde(default)]
    pub auto_compact_window_elevation: Option<AutoCompactWindowElevation>,
}

/// The shaping floor's raise of a startup's auto-compaction window, as the
/// startup replies carry it (#2235): the requested value — `auto`, a
/// percentage or the resolved token count — and the tokens in force.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoCompactWindowElevation {
    pub requested: WindowRequest,
    pub effective_tokens: u64,
}

/// The requested value of a startup auto-compaction window, as it entered
/// the startup parameter.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum WindowRequest {
    /// `auto`, or a percentage such as `"40%"`.
    Text(String),
    Tokens(u64),
}

impl AutoCompactWindowElevation {
    /// The notice line clients show once per startup (#2235).
    pub fn notice(&self) -> String {
        let requested = match &self.requested {
            WindowRequest::Text(text) => text.clone(),
            WindowRequest::Tokens(tokens) => tokens.to_string(),
        };
        format!(
            "auto-compaction window {requested} raised to {} tokens (the shaping floor)",
            self.effective_tokens
        )
    }
}

/// The managed worktree a creation made: the task id and its directory
/// under the product home, from the `worktree` member of the reply.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWorktree {
    pub task_id: String,
    pub root: String,
}

#[derive(Deserialize)]
pub struct ProviderCatalogSnapshot {
    pub catalog: Option<ProviderCatalog>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCatalog {
    pub version: u32,
    pub models: Vec<CatalogModel>,
    pub disabled_model_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub capabilities: dim_agent_types::CatalogCapabilities,
    #[serde(default)]
    pub missing_limits: Vec<String>,
    pub unavailable_reason: Option<String>,
    #[serde(default)]
    pub zdr: bool,
    pub metadata: Option<CatalogPreferences>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPreferences {
    pub reasoning: Option<dim_agent_types::ModelReasoning>,
    pub service_tier: Option<dim_agent_types::ModelServiceTier>,
    /// How the catalog identified this entry's id.
    #[serde(default)]
    pub identification: Option<Identification>,
    /// The row the projected entry is copied from.
    #[serde(default)]
    pub matched_provider_id: Option<String>,
    #[serde(default)]
    pub matched_model_id: Option<String>,
}

/// What identification made of one id, as the catalog and the management view
/// carry it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identification {
    /// The step's own word: `provider-exact`, `qualified`, `token`,
    /// `canonical`, `custom-provider`, `merge` or `ambiguous`.
    pub rule: String,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    /// One entry per limit the row did not declare, naming what supplied it.
    #[serde(default)]
    pub filled: Vec<Filled>,
}

/// One limit the row did not declare, and the entry that supplied it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filled {
    pub field: String,
    pub value: u64,
    pub provider_id: String,
    pub model_id: String,
}

/// One row an ambiguity refused.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub provider_id: String,
    pub model_id: String,
}

/// A Workflow run summary as `workflow.status { run_id }` and
/// `workflow.control` return it. The run archive validates the record; this
/// is the part the client shows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowRun {
    pub run_id: String,
    pub name: String,
    pub state: WorkflowState,
    pub cwd: String,
    #[serde(deserialize_with = "timestamp")]
    pub created_at: u64,
    #[serde(deserialize_with = "timestamp")]
    pub updated_at: u64,
    #[serde(deserialize_with = "optional_timestamp")]
    pub ended_at: Option<u64>,
    /// The last event the owner published for this run in this process; a
    /// notice at or below it is already part of this record.
    pub event_sequence: u64,
    pub report: WorkflowReport,
    #[serde(default)]
    pub result: Option<WorkflowResult>,
    #[serde(default)]
    pub error: Option<WorkflowFailure>,
}

/// The final result as a bounded preview; the archive keeps the whole one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowResult {
    pub preview: String,
    pub truncated: bool,
    pub bytes: u64,
}

/// Why a run or an activity failed, as the owner classifies it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowState {
    Running,
    Paused,
    Stopping,
    Stopped,
    Failed,
    Completed,
}

impl WorkflowState {
    pub fn unfinished(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Stopping)
    }

    /// The state a stored or published name denotes.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "running" => Self::Running,
            "paused" => Self::Paused,
            "stopping" => Self::Stopping,
            "stopped" => Self::Stopped,
            "failed" => Self::Failed,
            "completed" => Self::Completed,
            _ => return None,
        })
    }
}

/// One page of a run's activities, from the status reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowPage {
    pub items: Vec<WorkflowActivity>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    pub total: u32,
    pub truncated: bool,
}

/// One stage call of a run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowActivity {
    pub call_index: u32,
    pub attempt: u32,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    pub state: ActivityState,
    #[serde(default)]
    pub session_id: Option<String>,
    pub output_preview: String,
    pub output_truncated: bool,
    #[serde(default)]
    pub error: Option<WorkflowFailure>,
    #[serde(deserialize_with = "timestamp")]
    pub started_at: u64,
    #[serde(deserialize_with = "optional_timestamp")]
    pub ended_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Lost,
}

impl ActivityState {
    /// The state a stored or published name denotes.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "lost" => Self::Lost,
            _ => return None,
        })
    }
}

/// The status reply for one run: its summary and one page of activities.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowStatus {
    pub run: WorkflowRun,
    pub activities: WorkflowPage,
}

/// The recent-runs form of `workflow.status` scoped to a Session: its runs
/// without their activity pages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowRecent {
    pub runs: Vec<WorkflowRun>,
}

/// Report settlement, apart from the run's own outcome.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowReport {
    pub state: ReportState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportState {
    None,
    Pending,
    Delivered,
    Undeliverable,
}

impl ReportState {
    /// The state a stored or published name denotes.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "none" => Self::None,
            "pending" => Self::Pending,
            "delivered" => Self::Delivered,
            "undeliverable" => Self::Undeliverable,
            _ => return None,
        })
    }
}

/// One change a run owner published as a `session.notice` of source
/// `workflow`; the archive stays authoritative.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkflowEvent {
    pub run_id: String,
    pub sequence: u64,
    #[serde(rename = "type")]
    pub kind: WorkflowEventKind,
    /// The state of the run, the activity or the report the event is about.
    pub state: String,
    #[serde(default)]
    pub call_index: Option<u32>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum WorkflowEventKind {
    #[serde(rename = "run.changed")]
    RunChanged,
    #[serde(rename = "activity.changed")]
    ActivityChanged,
    #[serde(rename = "progress.log")]
    ProgressLog,
    #[serde(rename = "progress.phase")]
    ProgressPhase,
    #[serde(rename = "report.changed")]
    ReportChanged,
}

fn timestamp<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    crate::usage::parse_rfc3339_ms(&text)
        .ok_or_else(|| serde::de::Error::custom("Invalid Workflow timestamp"))
}

fn optional_timestamp<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    match Option::<String>::deserialize(deserializer)? {
        Some(text) => crate::usage::parse_rfc3339_ms(&text)
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("Invalid Workflow timestamp")),
        None => Ok(None),
    }
}

/// The run a successful `workflow` tool result names and the state it saw:
/// `start` and `submit` return `{run_id, name, state}`, `status` the stored
/// `{run, activities}` and `control` the run summary itself.
pub fn workflow_tool_run(result: &ToolResult) -> Option<(String, WorkflowState)> {
    #[derive(Deserialize)]
    struct Observed {
        run_id: String,
        state: WorkflowState,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Summary(Observed),
        Status { run: Observed },
    }
    if result.is_error == Some(true) {
        return None;
    }
    let structured = serde_json::Value::Object(result.structured_content.clone()?);
    Some(match serde_json::from_value(structured).ok()? {
        Reply::Summary(run) => (run.run_id, run.state),
        Reply::Status { run } => (run.run_id, run.state),
    })
}

/// The run and outcome of a `<dim-workflow kind="report" ...>` input block.
pub fn workflow_report(text: &str) -> Option<(String, WorkflowState)> {
    let rest = text.strip_prefix(r#"<dim-workflow kind="report" run=""#)?;
    let (run, rest) = rest.split_once('"')?;
    let (status, _) = rest.strip_prefix(r#" status=""#)?.split_once('"')?;
    let status = serde_json::from_value(serde_json::Value::String(status.to_owned())).ok()?;
    Some((unescape(run), status))
}

/// A `session.submit` receipt: the input the branch wrote, and the checks'
/// warnings.
#[derive(Deserialize)]
pub struct SubmissionReceipt {
    pub event: SubmittedInput,
    #[serde(default)]
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
}

/// The `input/message` event a submission wrote.
#[derive(Deserialize)]
pub struct SubmittedInput {
    /// The written input's id; empty when the reply names none.
    #[serde(default)]
    pub id: String,
}

/// The warnings a reply carries: the submit checks' work that did not happen
/// (Hooks A.6.2). An absent list is no warning.
pub fn warnings(reply: &Value) -> Vec<dim_agent_types::SubmitWarning> {
    reply
        .get("warnings")
        .and_then(|warnings| serde_json::from_value(warnings.clone()).ok())
        .unwrap_or_default()
}

/// Reverses the marker's attribute escaping.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
