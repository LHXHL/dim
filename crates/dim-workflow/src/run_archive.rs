//! The per-run archive under `<product>/workflow/runs`.
//!
//! One run owns one directory: `run.json`, the immutable `script.js` and
//! `args.json` snapshots, `result.json` and one file per activity under
//! `activities/<call_index>-<attempt>.json`. Run records are permanent;
//! `runs/index.json` is a bounded cache of the most recent ones, and `run.json`
//! stays authoritative, so a run outside the cache is still read by id. Every
//! file is replaced atomically and read with the bound its format declares.
//!
//! Run records here are `dim.workflow.run/v1` and carry no step fields. The old
//! `workflow/runs.json` store is a different format with a different owner and
//! is not read by this module.

use crate::script_definition::{MAX_ARGS_BYTES, MAX_SOURCE_BYTES, is_valid_name, source_hash};
use crate::storage::{self, ReadError};
use dim_agent_types::{ModelId, PermissionPolicy};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

pub const WORKFLOW_DIR: &str = "workflow";
pub const SCRIPT_FILE: &str = "script.js";
pub const ARGS_FILE: &str = "args.json";
pub const RUN_FILE: &str = "run.json";
pub const RESULT_FILE: &str = "result.json";
pub const ACTIVITIES_DIR: &str = "activities";
pub const INDEX_FILE: &str = "index.json";

pub const RUN_FORMAT: &str = "dim.workflow.run/v1";
pub const ACTIVITY_FORMAT: &str = "dim.workflow.activity/v2";
pub const RESULT_FORMAT: &str = "dim.workflow.result/v1";
pub const INDEX_FORMAT: &str = "dim.workflow.index/v1";

pub const MAX_RUN_ID_BYTES: usize = 128;
pub const MAX_CALL_INDEX: u32 = 999_999;
pub const MAX_ATTEMPT: u32 = 99;
pub const MAX_RUN_BYTES: usize = 64 * 1024;
pub const MAX_ACTIVITY_BYTES: usize = 6 * MAX_STAGE_OUTPUT_BYTES + 16 * 1024;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_RESULT_FILE_BYTES: usize = MAX_RESULT_BYTES + 4 * 1024;
pub const MAX_STAGE_OUTPUT_BYTES: usize = 32 * 1024;
/// How many run summaries `runs/index.json` keeps, newest first. The run
/// directories are the run list; this only bounds the recent-run cache.
pub const MAX_INDEX_RUNS: usize = 10_000;
/// The read and write bound of one index file. The entry cap keeps what this
/// process writes well below it, so only a damaged file reaches this bound.
pub const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ACTIVITIES: u32 = 256;
pub const MAX_CONCURRENT_STAGES: u32 = 8;
/// How many runs may be `running` or `stopping` at once; a paused run does not
/// count.
pub const MAX_ACTIVE_RUNS: usize = 4;
pub const MAX_RUN_MS: u64 = 24 * 60 * 60 * 1000;
pub const MAX_STAGE_MS: u64 = 2 * 60 * 60 * 1000;
pub const MAX_FAILURE_CODE_CHARS: usize = 64;
pub const MAX_FAILURE_MESSAGE_BYTES: usize = 4 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("invalid run id {0:?}")]
    InvalidRunId(String),
    #[error("invalid run name {0:?}")]
    InvalidName(String),
    #[error("run {0} was not found")]
    RunNotFound(String),
    #[error("activity {0}:{1} was not found")]
    ActivityNotFound(u32, u32),
    #[error("run {0} already exists")]
    RunExists(String),
    #[error("activity {call_index}:{attempt} is out of range")]
    ActivityOutOfRange { call_index: u32, attempt: u32 },
    #[error("invalid data at {path}: {message}")]
    InvalidData { path: PathBuf, message: String },
    #[error("{what} exceeds {limit} bytes")]
    LimitExceeded { what: &'static str, limit: usize },
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl ArchiveError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::RunNotFound(_) => "run_not_found",
            Self::ActivityNotFound(_, _) => "activity_not_found",
            Self::LimitExceeded { .. } => "limit_exceeded",
            Self::Io { .. } => "storage_error",
            Self::InvalidRunId(_)
            | Self::InvalidName(_)
            | Self::RunExists(_)
            | Self::ActivityOutOfRange { .. }
            | Self::InvalidData { .. } => "invalid_data",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Paused,
    Stopping,
    Stopped,
    Failed,
    Completed,
}

impl RunState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Failed | Self::Completed)
    }

    /// States that count against run admission; a paused run does not.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Stopping)
    }

    /// The stored name of this state.
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Completed => "completed",
        }
    }

    pub fn reports(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Submit,
    Project,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartedBy {
    Tool,
    Management,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    #[default]
    None,
    Pending,
    Delivered,
    Undeliverable,
}

impl ReportState {
    fn carries_submission(self) -> bool {
        !matches!(self, Self::None)
    }

    /// The stored name of this state.
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Undeliverable => "undeliverable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    Lost,
}

impl ActivityState {
    /// The stored name of this state.
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Lost => "lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallerRef {
    pub session_id: String,
    pub branch_id: String,
    pub call_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportTarget {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSnapshot {
    pub script: String,
    pub args: String,
    pub source_hash: String,
}

impl ScriptSnapshot {
    pub fn new(source_hash: impl Into<String>) -> Self {
        Self {
            script: SCRIPT_FILE.to_string(),
            args: ARGS_FILE.to_string(),
            source_hash: source_hash.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLimits {
    pub max_activities: u32,
    pub max_concurrent_stages: u32,
    pub max_run_ms: u64,
    pub max_stage_ms: u64,
    pub max_result_bytes: u64,
    pub max_stage_output_bytes: u64,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            max_activities: MAX_ACTIVITIES,
            max_concurrent_stages: MAX_CONCURRENT_STAGES,
            max_run_ms: MAX_RUN_MS,
            max_stage_ms: MAX_STAGE_MS,
            max_result_bytes: MAX_RESULT_BYTES as u64,
            max_stage_output_bytes: MAX_STAGE_OUTPUT_BYTES as u64,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportRecord {
    pub state: ReportState,
    pub submission_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRecord {
    pub format: String,
    pub run_id: String,
    pub name: String,
    pub source: RunSource,
    pub started_by: StartedBy,
    pub state: RunState,
    pub cwd: String,
    pub caller: CallerRef,
    pub report_to: Option<ReportTarget>,
    pub policy_cap: Option<PermissionPolicy>,
    pub snapshot: ScriptSnapshot,
    pub limits: RunLimits,
    pub report: ReportRecord,
    pub created_at: String,
    pub updated_at: String,
    pub ended_at: Option<String>,
    pub result_file: Option<String>,
    pub error: Option<Failure>,
    /// Whether this terminal run's recorded stage Sessions are confirmed
    /// deleted. Startup recovery skips a marked run and retries an unmarked
    /// one, so a refused or unconfirmed delete stays pending.
    #[serde(default)]
    pub stage_sessions_cleaned: bool,
}

impl RunRecord {
    pub fn new(
        run_id: impl Into<String>,
        name: impl Into<String>,
        source: RunSource,
        started_by: StartedBy,
        cwd: impl Into<String>,
        caller: CallerRef,
        snapshot: ScriptSnapshot,
    ) -> Self {
        let now = now();
        Self {
            format: RUN_FORMAT.to_string(),
            run_id: run_id.into(),
            name: name.into(),
            source,
            started_by,
            state: RunState::Running,
            cwd: cwd.into(),
            caller,
            report_to: None,
            policy_cap: None,
            snapshot,
            limits: RunLimits::default(),
            report: ReportRecord::default(),
            created_at: now.clone(),
            updated_at: now,
            ended_at: None,
            result_file: None,
            error: None,
            stage_sessions_cleaned: false,
        }
    }

    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if self.format != RUN_FORMAT {
            return Err(invalid(path, format!("the format must be {RUN_FORMAT:?}")));
        }
        if !valid_run_id(&self.run_id) {
            return Err(invalid(path, format!("invalid run id {:?}", self.run_id)));
        }
        if !is_valid_name(&self.name) {
            return Err(invalid(path, format!("invalid name {:?}", self.name)));
        }
        if !Path::new(&self.cwd).is_absolute() {
            return Err(invalid(
                path,
                format!("the cwd {:?} must be absolute", self.cwd),
            ));
        }
        if self.caller.session_id.is_empty()
            || self.caller.branch_id.is_empty()
            || self.caller.call_id.is_empty()
        {
            return Err(invalid(path, "the caller identity must be complete"));
        }
        if let Some(report_to) = &self.report_to
            && (report_to.session_id.is_empty() || report_to.branch_id.is_empty())
        {
            return Err(invalid(path, "the report target must be complete"));
        }
        if self.snapshot.script != SCRIPT_FILE || self.snapshot.args != ARGS_FILE {
            return Err(invalid(
                path,
                "the snapshot must name script.js and args.json",
            ));
        }
        if !valid_digest(&self.snapshot.source_hash) {
            return Err(invalid(path, "the source hash must be a SHA-256 digest"));
        }
        self.limits.validate(path)?;
        if self.report.state.carries_submission() != self.report.submission_id.is_some() {
            return Err(invalid(
                path,
                "report.submission_id must be present exactly when a report was submitted",
            ));
        }
        if let Some(submission_id) = &self.report.submission_id
            && submission_id.is_empty()
        {
            return Err(invalid(path, "report.submission_id must not be empty"));
        }
        if !valid_timestamp(&self.created_at) || !valid_timestamp(&self.updated_at) {
            return Err(invalid(path, "the timestamps must be RFC 3339"));
        }
        if let Some(ended_at) = &self.ended_at
            && !valid_timestamp(ended_at)
        {
            return Err(invalid(path, "ended_at must be RFC 3339"));
        }
        if self.state.is_terminal() && self.ended_at.is_none() {
            return Err(invalid(path, "a terminal run must have ended_at"));
        }
        if let Some(result_file) = &self.result_file
            && result_file != RESULT_FILE
        {
            return Err(invalid(
                path,
                format!("result_file must be {RESULT_FILE:?}"),
            ));
        }
        if self.state == RunState::Completed && self.result_file.is_none() {
            return Err(invalid(path, "a completed run must have a result file"));
        }
        if self.stage_sessions_cleaned && !self.state.is_terminal() {
            return Err(invalid(
                path,
                "only a terminal run may mark its stage Sessions cleaned",
            ));
        }
        if let Some(error) = &self.error {
            error.validate(path)?;
        }
        Ok(())
    }
}

impl RunLimits {
    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if self.max_activities == 0 || self.max_activities > MAX_ACTIVITIES {
            return Err(invalid(path, "max_activities is out of range"));
        }
        if self.max_concurrent_stages == 0 || self.max_concurrent_stages > MAX_CONCURRENT_STAGES {
            return Err(invalid(path, "max_concurrent_stages is out of range"));
        }
        if self.max_run_ms == 0 || self.max_run_ms > MAX_RUN_MS {
            return Err(invalid(path, "max_run_ms is out of range"));
        }
        if self.max_stage_ms == 0 || self.max_stage_ms > MAX_STAGE_MS {
            return Err(invalid(path, "max_stage_ms is out of range"));
        }
        if self.max_result_bytes == 0 || self.max_result_bytes > MAX_RESULT_BYTES as u64 {
            return Err(invalid(path, "max_result_bytes is out of range"));
        }
        if self.max_stage_output_bytes == 0
            || self.max_stage_output_bytes > MAX_STAGE_OUTPUT_BYTES as u64
        {
            return Err(invalid(path, "max_stage_output_bytes is out of range"));
        }
        Ok(())
    }
}

impl Failure {
    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if !in_chars(&self.code, 1, MAX_FAILURE_CODE_CHARS) {
            return Err(invalid(
                path,
                format!("a failure code must be 1 to {MAX_FAILURE_CODE_CHARS} characters"),
            ));
        }
        if self.message.len() > MAX_FAILURE_MESSAGE_BYTES {
            return Err(invalid(
                path,
                format!("a failure message must be at most {MAX_FAILURE_MESSAGE_BYTES} bytes"),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityRecord {
    pub format: String,
    pub run_id: String,
    pub call_index: u32,
    pub attempt: u32,
    pub kind: ActivityKind,
    pub label: Option<String>,
    pub phase: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelId>,
    pub tools: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub input_hash: String,
    pub state: ActivityState,
    pub session_id: Option<String>,
    pub submission_id: String,
    /// Set when the attempt's first launch created a child without a policy,
    /// before the run recorded its effective policy: a replay repeats that
    /// request shape so the Sessions face answers the child it already made.
    #[serde(default)]
    pub launch_reserved: bool,
    pub input_event_id: Option<String>,
    pub output: Option<String>,
    pub error: Option<Failure>,
    pub created_at: String,
    pub updated_at: String,
}

impl ActivityRecord {
    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if self.format != ACTIVITY_FORMAT {
            return Err(invalid(
                path,
                format!("the format must be {ACTIVITY_FORMAT:?}"),
            ));
        }
        if !valid_run_id(&self.run_id) {
            return Err(invalid(path, format!("invalid run id {:?}", self.run_id)));
        }
        if self.call_index > MAX_CALL_INDEX || self.attempt > MAX_ATTEMPT {
            return Err(invalid(
                path,
                format!(
                    "call index {} and attempt {} are out of range",
                    self.call_index, self.attempt
                ),
            ));
        }
        if let Some(label) = &self.label
            && !in_chars(label, 1, 128)
        {
            return Err(invalid(path, "a label must be 1 to 128 characters"));
        }
        if let Some(phase) = &self.phase
            && !in_chars(phase, 1, 64)
        {
            return Err(invalid(path, "a phase must be 1 to 64 characters"));
        }
        if let Some(agent) = &self.agent
            && agent.is_empty()
        {
            return Err(invalid(path, "an agent must not be empty"));
        }
        if let Some(tools) = &self.tools {
            validate_tool_names(path, tools, "tools")?;
        }
        if let Some(skills) = &self.skills {
            validate_tool_names(path, skills, "skills")?;
        }
        if !valid_digest(&self.input_hash) {
            return Err(invalid(path, "the input hash must be a SHA-256 digest"));
        }
        let expected = format!("{}:{}:{}", self.run_id, self.call_index, self.attempt);
        if self.submission_id != expected {
            return Err(invalid(
                path,
                format!("the submission id must be {expected:?}"),
            ));
        }
        if let Some(session_id) = &self.session_id
            && session_id.is_empty()
        {
            return Err(invalid(path, "a session id must not be empty"));
        }
        if self.state == ActivityState::Queued && self.session_id.is_some() {
            return Err(invalid(path, "a queued activity has no session"));
        }
        if self.state == ActivityState::Running && self.session_id.is_none() {
            return Err(invalid(path, "a running activity has a session"));
        }
        if let Some(event_id) = &self.input_event_id
            && event_id.is_empty()
        {
            return Err(invalid(path, "an input event id must not be empty"));
        }
        if let Some(output) = &self.output
            && output.len() > MAX_STAGE_OUTPUT_BYTES
        {
            return Err(invalid(
                path,
                format!("a stage output must be at most {MAX_STAGE_OUTPUT_BYTES} bytes"),
            ));
        }
        if let Some(error) = &self.error {
            error.validate(path)?;
        }
        if !valid_timestamp(&self.created_at) || !valid_timestamp(&self.updated_at) {
            return Err(invalid(path, "the timestamps must be RFC 3339"));
        }
        Ok(())
    }
}

fn validate_tool_names(path: &Path, names: &[String], what: &str) -> Result<(), ArchiveError> {
    let mut seen = HashSet::new();
    for name in names {
        if !in_chars(name, 1, 128) {
            return Err(invalid(
                path,
                format!("a {what} name must be 1 to 128 characters"),
            ));
        }
        if !seen.insert(name) {
            return Err(invalid(
                path,
                format!("the {what} name {name:?} is listed twice"),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultRecord {
    pub format: String,
    pub run_id: String,
    pub value: Value,
    pub bytes: u64,
}

impl ResultRecord {
    pub fn new(run_id: impl Into<String>, value: Value) -> Result<Self, ArchiveError> {
        let run_id = run_id.into();
        if !valid_run_id(&run_id) {
            return Err(ArchiveError::InvalidRunId(run_id));
        }
        let bytes = serde_json::to_vec(&value).map_err(|error| ArchiveError::InvalidData {
            path: PathBuf::from(RESULT_FILE),
            message: format!("the result cannot be serialized: {error}"),
        })?;
        if bytes.len() > MAX_RESULT_BYTES {
            return Err(ArchiveError::LimitExceeded {
                what: "run result",
                limit: MAX_RESULT_BYTES,
            });
        }
        Ok(Self {
            format: RESULT_FORMAT.to_string(),
            run_id,
            value,
            bytes: bytes.len() as u64,
        })
    }

    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if self.format != RESULT_FORMAT {
            return Err(invalid(
                path,
                format!("the format must be {RESULT_FORMAT:?}"),
            ));
        }
        if !valid_run_id(&self.run_id) {
            return Err(invalid(path, "invalid run id"));
        }
        let bytes = serde_json::to_vec(&self.value)
            .map_err(|error| invalid(path, format!("the result cannot be serialized: {error}")))?;
        if bytes.len() > MAX_RESULT_BYTES {
            return Err(invalid(
                path,
                format!("the result exceeds {MAX_RESULT_BYTES} bytes"),
            ));
        }
        if self.bytes != bytes.len() as u64 {
            return Err(invalid(
                path,
                format!(
                    "the recorded size {} does not match {} bytes",
                    self.bytes,
                    bytes.len()
                ),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunIndexEntry {
    pub run_id: String,
    pub name: String,
    pub state: RunState,
    pub created_at: String,
    pub ended_at: Option<String>,
}

impl RunIndexEntry {
    pub fn from_run(run: &RunRecord) -> Self {
        Self {
            run_id: run.run_id.clone(),
            name: run.name.clone(),
            state: run.state,
            created_at: run.created_at.clone(),
            ended_at: run.ended_at.clone(),
        }
    }

    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if !valid_run_id(&self.run_id) {
            return Err(invalid(path, format!("invalid run id {:?}", self.run_id)));
        }
        if !is_valid_name(&self.name) {
            return Err(invalid(path, format!("invalid name {:?}", self.name)));
        }
        if !valid_timestamp(&self.created_at) {
            return Err(invalid(path, "created_at must be RFC 3339"));
        }
        if let Some(ended_at) = &self.ended_at
            && !valid_timestamp(ended_at)
        {
            return Err(invalid(path, "ended_at must be RFC 3339"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunIndex {
    pub format: String,
    pub runs: Vec<RunIndexEntry>,
}

impl RunIndex {
    pub fn empty() -> Self {
        Self {
            format: INDEX_FORMAT.to_string(),
            runs: Vec::new(),
        }
    }

    /// Sorts the entries newest first and keeps the newest [`MAX_INDEX_RUNS`].
    fn bound(&mut self) {
        sort_runs(&mut self.runs);
        self.runs.truncate(MAX_INDEX_RUNS);
    }

    fn validate(&self, path: &Path) -> Result<(), ArchiveError> {
        if self.format != INDEX_FORMAT {
            return Err(invalid(
                path,
                format!("the format must be {INDEX_FORMAT:?}"),
            ));
        }
        let mut seen = HashSet::new();
        for entry in &self.runs {
            entry.validate(path)?;
            if !seen.insert(entry.run_id.as_str()) {
                return Err(invalid(
                    path,
                    format!("the run {:?} is listed twice", entry.run_id),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct RebuiltIndex {
    /// The recent cache to write, newest first.
    pub index: RunIndex,
    /// Every readable run, newest first, so recovery sees the runs the cache
    /// leaves out.
    pub runs: Vec<RunIndexEntry>,
    pub orphans: Vec<String>,
}

/// One product directory's `workflow` tree.
///
/// One process owns a product directory: the mutexes here serialize every
/// index write and every run-record read-check-write within it.
pub struct RunArchive {
    product: PathBuf,
    index: Mutex<()>,
    runs: Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl RunArchive {
    pub fn new(product: impl Into<PathBuf>) -> Self {
        Self {
            product: product.into(),
            index: Mutex::new(()),
            runs: Mutex::new(HashMap::new()),
        }
    }

    /// Runs `act` while holding one run's record lock.
    ///
    /// The lock covers the read, the decision and the write of one run record,
    /// so a control request cannot overwrite a record the run's own task wrote
    /// between the two. It is not reentrant: `act` reads and writes through
    /// [`RunArchive::read_run`] and [`RunArchive::write_run`] directly.
    pub fn with_run_lock<T>(&self, run_id: &str, act: impl FnOnce() -> T) -> T {
        let lock = self.run_lock(run_id);
        let _held = lock.lock().expect("workflow run lock");
        act()
    }

    fn run_lock(&self, run_id: &str) -> Arc<Mutex<()>> {
        let mut runs = self.runs.lock().expect("workflow run locks");
        if let Some(lock) = runs.get(run_id).and_then(Weak::upgrade) {
            return lock;
        }
        runs.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(Mutex::new(()));
        runs.insert(run_id.to_string(), Arc::downgrade(&lock));
        lock
    }

    /// The product directory this archive belongs to.
    pub fn product(&self) -> &Path {
        &self.product
    }

    pub fn root(&self) -> PathBuf {
        self.product.join(WORKFLOW_DIR)
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.root().join("runs")
    }

    pub fn index_path(&self) -> PathBuf {
        self.runs_dir().join(INDEX_FILE)
    }

    pub fn run_dir(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        check_run_id(run_id)?;
        Ok(self.runs_dir().join(run_id))
    }

    pub fn run_file(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        Ok(self.run_dir(run_id)?.join(RUN_FILE))
    }

    pub fn script_file(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        Ok(self.run_dir(run_id)?.join(SCRIPT_FILE))
    }

    pub fn args_file(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        Ok(self.run_dir(run_id)?.join(ARGS_FILE))
    }

    pub fn result_file(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        Ok(self.run_dir(run_id)?.join(RESULT_FILE))
    }

    pub fn activities_dir(&self, run_id: &str) -> Result<PathBuf, ArchiveError> {
        Ok(self.run_dir(run_id)?.join(ACTIVITIES_DIR))
    }

    pub fn activity_file(
        &self,
        run_id: &str,
        call_index: u32,
        attempt: u32,
    ) -> Result<PathBuf, ArchiveError> {
        Ok(self
            .activities_dir(run_id)?
            .join(activity_file_name(call_index, attempt)?))
    }

    /// Writes a new run directory: `script.js`, `args.json`, then `run.json`.
    ///
    /// Any failure removes the directory and leaves no run behind.
    pub fn create_run(
        &self,
        run: &RunRecord,
        script: &str,
        args: &str,
    ) -> Result<(), ArchiveError> {
        let directory = self.run_dir(&run.run_id)?;
        let run_path = directory.join(RUN_FILE);
        run.validate(&run_path)?;
        if script.len() > MAX_SOURCE_BYTES {
            return Err(ArchiveError::LimitExceeded {
                what: "script snapshot",
                limit: MAX_SOURCE_BYTES,
            });
        }
        if args.len() > MAX_ARGS_BYTES {
            return Err(ArchiveError::LimitExceeded {
                what: "args snapshot",
                limit: MAX_ARGS_BYTES,
            });
        }
        if source_hash(script.as_bytes()) != run.snapshot.source_hash {
            return Err(invalid(
                &run_path,
                "the snapshot source hash does not match the script",
            ));
        }
        if directory.exists() {
            return Err(ArchiveError::RunExists(run.run_id.clone()));
        }
        let created = (|| {
            fs::create_dir_all(&directory).map_err(|source| ArchiveError::Io {
                path: directory.clone(),
                source,
            })?;
            write_file(&directory.join(SCRIPT_FILE), script.as_bytes())?;
            write_file(&directory.join(ARGS_FILE), args.as_bytes())?;
            self.write_json(&run_path, run, MAX_RUN_BYTES, "run record")
        })();
        if created.is_err() {
            let _ = fs::remove_dir_all(&directory);
        }
        created
    }

    pub fn read_run(&self, run_id: &str) -> Result<RunRecord, ArchiveError> {
        let path = self.run_file(run_id)?;
        let Some(run) = self.read_json::<RunRecord>(&path, MAX_RUN_BYTES, "run record")? else {
            return Err(ArchiveError::RunNotFound(run_id.to_string()));
        };
        run.validate(&path)?;
        if run.run_id != run_id {
            return Err(invalid(&path, "the run id does not match the directory"));
        }
        Ok(run)
    }

    pub fn write_run(&self, run: &RunRecord) -> Result<(), ArchiveError> {
        let path = self.run_file(&run.run_id)?;
        run.validate(&path)?;
        self.write_json(&path, run, MAX_RUN_BYTES, "run record")
    }

    pub fn read_script(&self, run_id: &str) -> Result<String, ArchiveError> {
        let path = self.script_file(run_id)?;
        self.read_required(run_id, &path, MAX_SOURCE_BYTES, "script snapshot")
    }

    pub fn read_args(&self, run_id: &str) -> Result<String, ArchiveError> {
        let path = self.args_file(run_id)?;
        self.read_required(run_id, &path, MAX_ARGS_BYTES, "args snapshot")
    }

    pub fn write_result(&self, result: &ResultRecord) -> Result<(), ArchiveError> {
        let path = self.result_file(&result.run_id)?;
        result.validate(&path)?;
        self.write_json(&path, result, MAX_RESULT_FILE_BYTES, "run result")
    }

    pub fn read_result(&self, run_id: &str) -> Result<ResultRecord, ArchiveError> {
        let path = self.result_file(run_id)?;
        let Some(result) =
            self.read_json::<ResultRecord>(&path, MAX_RESULT_FILE_BYTES, "run result")?
        else {
            return Err(ArchiveError::RunNotFound(run_id.to_string()));
        };
        result.validate(&path)?;
        if result.run_id != run_id {
            return Err(invalid(&path, "the run id does not match the directory"));
        }
        Ok(result)
    }

    pub fn write_activity(&self, activity: &ActivityRecord) -> Result<(), ArchiveError> {
        let path = self.activity_file(&activity.run_id, activity.call_index, activity.attempt)?;
        activity.validate(&path)?;
        self.write_json(&path, activity, MAX_ACTIVITY_BYTES, "activity record")
    }

    pub fn read_activity(
        &self,
        run_id: &str,
        call_index: u32,
        attempt: u32,
    ) -> Result<ActivityRecord, ArchiveError> {
        let path = self.activity_file(run_id, call_index, attempt)?;
        let Some(activity) =
            self.read_json::<ActivityRecord>(&path, MAX_ACTIVITY_BYTES, "activity record")?
        else {
            return Err(ArchiveError::ActivityNotFound(call_index, attempt));
        };
        activity.validate(&path)?;
        if activity.run_id != run_id
            || activity.call_index != call_index
            || activity.attempt != attempt
        {
            return Err(invalid(
                &path,
                "the activity identity does not match its file name",
            ));
        }
        Ok(activity)
    }

    /// Reads a run's activities in call order.
    pub fn list_activities(&self, run_id: &str) -> Result<Vec<ActivityRecord>, ArchiveError> {
        let directory = self.activities_dir(run_id)?;
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(ArchiveError::Io {
                    path: directory,
                    source,
                });
            }
        };
        let mut activities = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ArchiveError::Io {
                path: directory.clone(),
                source,
            })?;
            let Some((call_index, attempt)) = entry
                .file_name()
                .to_str()
                .and_then(parse_activity_file_name)
            else {
                continue;
            };
            activities.push(self.read_activity(run_id, call_index, attempt)?);
        }
        activities.sort_by_key(|activity| (activity.call_index, activity.attempt));
        Ok(activities)
    }

    /// Reads `runs/index.json`; a missing file is the empty index.
    pub fn read_index(&self) -> Result<RunIndex, ArchiveError> {
        let path = self.index_path();
        let Some(index) = self.read_json::<RunIndex>(&path, MAX_INDEX_BYTES, "run index")? else {
            return Ok(RunIndex::empty());
        };
        index.validate(&path)?;
        Ok(index)
    }

    /// Writes the recent cache: newest first, at most [`MAX_INDEX_RUNS`].
    pub fn write_index(&self, index: &RunIndex) -> Result<(), ArchiveError> {
        let _index = self.index.lock().expect("workflow index");
        self.store_index(index.clone()).map(|_| ())
    }

    fn store_index(&self, mut index: RunIndex) -> Result<RunIndex, ArchiveError> {
        let path = self.index_path();
        index.bound();
        index.validate(&path)?;
        self.write_json(&path, &index, MAX_INDEX_BYTES, "run index")?;
        Ok(index)
    }

    /// Upserts one run's summary, rebuilding a missing or corrupt index first.
    ///
    /// The read and the write hold one lock, so simultaneous updates of
    /// different runs do not lose each other's entry. The cache keeps the
    /// newest runs and drops the oldest entry once it is full; the dropped
    /// run's own directory stays.
    pub fn update_index(&self, run: &RunRecord) -> Result<RunIndex, ArchiveError> {
        let _index = self.index.lock().expect("workflow index");
        let mut index = match self.read_index() {
            Ok(index) => index,
            Err(ArchiveError::InvalidData { .. }) => self.rebuild_index()?.index,
            Err(error) => return Err(error),
        };
        let entry = RunIndexEntry::from_run(run);
        match index
            .runs
            .iter_mut()
            .find(|item| item.run_id == entry.run_id)
        {
            Some(item) => *item = entry,
            None => index.runs.push(entry),
        }
        self.store_index(index)
    }

    /// Rebuilds the index from the `run.json` files under `runs/`.
    ///
    /// A directory without a readable `run.json` is reported as an orphan and
    /// is neither listed nor deleted; the other runs are indexed, so one
    /// damaged record does not hide the rest.
    pub fn rebuild_index(&self) -> Result<RebuiltIndex, ArchiveError> {
        let directory = self.runs_dir();
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(RebuiltIndex {
                    index: RunIndex::empty(),
                    runs: Vec::new(),
                    orphans: Vec::new(),
                });
            }
            Err(source) => {
                return Err(ArchiveError::Io {
                    path: directory,
                    source,
                });
            }
        };
        let mut runs = Vec::new();
        let mut orphans = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ArchiveError::Io {
                path: directory.clone(),
                source,
            })?;
            if !entry
                .file_type()
                .map_err(|source| ArchiveError::Io {
                    path: directory.clone(),
                    source,
                })?
                .is_dir()
            {
                continue;
            }
            let Some(run_id) = entry.file_name().to_str().map(str::to_string) else {
                orphans.push(entry.file_name().to_string_lossy().into_owned());
                continue;
            };
            if !valid_run_id(&run_id) {
                orphans.push(run_id);
                continue;
            }
            let path = entry.path().join(RUN_FILE);
            match self.read_json::<RunRecord>(&path, MAX_RUN_BYTES, "run record") {
                Ok(Some(run)) if run.validate(&path).is_ok() && run.run_id == run_id => {
                    runs.push(RunIndexEntry::from_run(&run));
                }
                _ => orphans.push(run_id),
            }
        }
        sort_runs(&mut runs);
        orphans.sort();
        let mut index = RunIndex {
            format: INDEX_FORMAT.to_string(),
            runs: runs.clone(),
        };
        index.bound();
        Ok(RebuiltIndex {
            index,
            runs,
            orphans,
        })
    }

    fn read_required(
        &self,
        run_id: &str,
        path: &Path,
        limit: usize,
        what: &'static str,
    ) -> Result<String, ArchiveError> {
        match self.read_text(path, limit, what)? {
            Some(text) => Ok(text),
            None if self.run_dir(run_id)?.exists() => {
                Err(invalid(path, format!("{what} is missing")))
            }
            None => Err(ArchiveError::RunNotFound(run_id.to_string())),
        }
    }

    fn read_text(
        &self,
        path: &Path,
        limit: usize,
        what: &'static str,
    ) -> Result<Option<String>, ArchiveError> {
        match storage::read_bounded(path, limit) {
            Ok(text) => Ok(text),
            Err(ReadError::TooLarge { .. }) => {
                Err(invalid(path, format!("{what} exceeds {limit} bytes")))
            }
            Err(ReadError::NotUtf8) => Err(invalid(path, format!("{what} is not UTF-8"))),
            Err(ReadError::Io(source)) => Err(ArchiveError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn read_json<T: DeserializeOwned>(
        &self,
        path: &Path,
        limit: usize,
        what: &'static str,
    ) -> Result<Option<T>, ArchiveError> {
        let Some(text) = self.read_text(path, limit, what)? else {
            return Ok(None);
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| invalid(path, format!("{what} must be JSON: {error}")))
    }

    fn write_json<T: Serialize>(
        &self,
        path: &Path,
        value: &T,
        limit: usize,
        what: &'static str,
    ) -> Result<(), ArchiveError> {
        let bytes = serde_json::to_vec(value)
            .map_err(|error| invalid(path, format!("{what} cannot be serialized: {error}")))?;
        if bytes.len() > limit {
            return Err(ArchiveError::LimitExceeded { what, limit });
        }
        write_file(path, &bytes)
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), ArchiveError> {
    storage::write_atomic(path, bytes).map_err(|source| ArchiveError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn check_run_id(run_id: &str) -> Result<(), ArchiveError> {
    if valid_run_id(run_id) {
        Ok(())
    } else {
        Err(ArchiveError::InvalidRunId(run_id.to_string()))
    }
}

/// Whether `run_id` is a safe single path component.
pub fn valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= MAX_RUN_ID_BYTES
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// `000000-00.json`: the call index and attempt in fixed width.
pub fn activity_file_name(call_index: u32, attempt: u32) -> Result<String, ArchiveError> {
    if call_index > MAX_CALL_INDEX || attempt > MAX_ATTEMPT {
        return Err(ArchiveError::ActivityOutOfRange {
            call_index,
            attempt,
        });
    }
    Ok(format!("{call_index:06}-{attempt:02}.json"))
}

pub fn parse_activity_file_name(name: &str) -> Option<(u32, u32)> {
    let stem = name.strip_suffix(".json")?;
    let (call_index, attempt) = stem.split_once('-')?;
    if call_index.len() != 6
        || attempt.len() != 2
        || !call_index.bytes().all(|byte| byte.is_ascii_digit())
        || !attempt.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((call_index.parse().ok()?, attempt.parse().ok()?))
}

/// The current time in the archive's RFC 3339 form.
pub fn now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn sort_runs(runs: &mut [RunIndexEntry]) {
    runs.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
}

fn valid_timestamp(text: &str) -> bool {
    text.parse::<jiff::Timestamp>().is_ok()
}

fn valid_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn in_chars(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.chars().count())
}

fn invalid(path: &Path, message: impl Into<String>) -> ArchiveError {
    ArchiveError::InvalidData {
        path: path.to_path_buf(),
        message: message.into(),
    }
}
