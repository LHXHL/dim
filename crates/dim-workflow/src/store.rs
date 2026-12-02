//! The `workflow/runs.json` record (A.4, §10.5).
//!
//! Inner v2 is the current TypeScript owner's document. It decodes into the
//! same records as inner v3; only a committed write persists v3. Decoding is
//! the persistence boundary: malformed JSON, unknown versions, unknown fields
//! and inconsistent records fail as `invalid_data` without changing bytes.

use crate::definition::{Definition, Parameters, Schema, Step};
use dim_agent_types::PermissionPolicy;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::fmt;

pub const STORE_FILE: &str = "workflow/runs.json";
pub const CHANGE_TOKEN_FILE: &str = "workflow/runs.version";
pub const INNER_VERSION: u32 = 3;
pub const LEGACY_INNER_VERSION: u32 = 2;
pub const MAX_STORE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_STAGES: usize = 256;
pub const MAX_LOGS: usize = 500;
pub const MAX_STAGE_RESULTS_BYTES: usize = 512 * 1024;
pub const MAX_STAGE_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_RUN_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_LOG_MESSAGE_BYTES: usize = 512;
pub const MAX_STAGE_REASON_BYTES: usize = 512;
pub const RETAINED_TERMINAL_RUNS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunSource {
    User,
    Project,
    Plugin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Stopping,
    Completed,
    Failed,
    Stopped,
    Interrupted,
}

impl RunState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running | Self::Stopping)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    Waiting,
    Launching,
    Running,
    Completed,
    Failed,
    Stopped,
    Skipped,
    Lost,
}

impl StageState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Waiting | Self::Launching | Self::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportTo {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartedBy {
    Management,
    Tool {
        session_id: String,
        branch_id: String,
        call_id: String,
    },
}

impl Serialize for StartedBy {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Management => serializer.serialize_str("management"),
            Self::Tool {
                session_id,
                branch_id,
                call_id,
            } => {
                let mut map = serializer.serialize_map(Some(4))?;
                map.serialize_entry("kind", "tool")?;
                map.serialize_entry("session_id", session_id)?;
                map.serialize_entry("branch_id", branch_id)?;
                map.serialize_entry("call_id", call_id)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for StartedBy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StartedByVisitor;
        impl<'de> Visitor<'de> for StartedByVisitor {
            type Value = StartedBy;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("management or a tool start")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value {
                    "management" => Ok(StartedBy::Management),
                    _ => Err(E::custom(format!("unknown run starter {value:?}"))),
                }
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let tool = ToolStartedBy::deserialize(MapAccessDeserializer::new(map))?;
                let _ = tool.kind;
                Ok(StartedBy::Tool {
                    session_id: tool.session_id,
                    branch_id: tool.branch_id,
                    call_id: tool.call_id,
                })
            }
        }
        deserializer.deserialize_any(StartedByVisitor)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
struct ToolStartedBy {
    kind: ToolKind,
    session_id: String,
    branch_id: String,
    call_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToolKind {
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Report {
    None,
    Pending {
        submission_id: String,
        attempt_open: bool,
    },
    Delivered,
    Undeliverable {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogEntry {
    pub at: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub id: String,
    pub step: u32,
    pub state: StageState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub run_id: String,
    pub name: String,
    pub source: RunSource,
    pub definition: Definition,
    pub params: Parameters,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_cap: Option<PermissionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_to: Option<ReportTo>,
    pub started_by: StartedBy,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    pub state: RunState,
    pub stages: Vec<Stage>,
    pub log: Vec<LogEntry>,
    pub report: Report,
    /// The script result, serialized once at the script boundary. Steps runs
    /// leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_text: Option<String>,
}

/// The decoded run store. Its `version` is always the current inner version;
/// decoding an inner-v2 document maps it into these records.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStore {
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct StoreError {
    pub code: &'static str,
    pub message: String,
}

impl StoreError {
    pub fn invalid_data(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_data",
            message: message.into(),
        }
    }
}

impl RunStore {
    /// Decodes one committed document. A missing file is no runs and belongs
    /// to the file owner, not here.
    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| StoreError::invalid_data(format!("invalid run store: {error}")))?;
        let version = value
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| StoreError::invalid_data("run store has no version"))?;
        match u32::try_from(version).ok() {
            Some(INNER_VERSION) => {
                let document: Version3 = serde_json::from_value(value)
                    .map_err(|error| StoreError::invalid_data(error.to_string()))?;
                document.store()
            }
            Some(LEGACY_INNER_VERSION) => {
                let document: Version2 = serde_json::from_value(value)
                    .map_err(|error| StoreError::invalid_data(error.to_string()))?;
                document.store()
            }
            _ => Err(StoreError::invalid_data(format!(
                "unsupported run store version {version}; expected {INNER_VERSION} or {LEGACY_INNER_VERSION}"
            ))),
        }
    }

    /// Encodes the current inner version. A loaded inner-v2 document becomes
    /// v3 on its first committed write.
    pub fn encode(&self) -> Result<String, StoreError> {
        self.validate()?;
        let text = serde_json::to_string(&Version3Ref {
            version: INNER_VERSION,
            runs: &self.runs,
        })
        .map_err(|error| StoreError::invalid_data(error.to_string()))?;
        if committed_bytes(&text) > MAX_STORE_BYTES {
            return Err(StoreError::invalid_data(
                "run store exceeds the 8 MiB payload",
            ));
        }
        Ok(text)
    }

    /// The text a start must fit, including every active run's remaining
    /// result, log and admitted-field allowance (A.4/A.18). The store text is
    /// measured as the JSON string the file service carries.
    pub fn projected_bytes(&self) -> usize {
        let text = serde_json::to_string(&Version3Ref {
            version: INNER_VERSION,
            runs: &self.runs,
        })
        .unwrap_or_default();
        let mut total = committed_bytes(&text);
        for run in self.runs.iter().filter(|run| !run.state.is_terminal()) {
            let agents: usize = run
                .definition
                .steps()
                .iter()
                .flat_map(Step::stages)
                .filter_map(|stage| stage.agent.as_deref())
                .map(committed_bytes)
                .sum();
            total = total.saturating_add(2 * (192 * 1024 + agents));
            let results: usize = run
                .stages
                .iter()
                .filter_map(|stage| stage.result_text.as_deref())
                .map(committed_bytes)
                .sum();
            total = total.saturating_add(2 * MAX_STAGE_RESULTS_BYTES.saturating_sub(results));
            let logs: usize = run
                .log
                .iter()
                .map(|entry| committed_bytes(&entry.message))
                .sum();
            total = total.saturating_add(
                2 * MAX_LOGS
                    .saturating_mul(MAX_LOG_MESSAGE_BYTES)
                    .saturating_sub(logs),
            );
        }
        total
    }

    /// Checks every record at the persistence boundary. Producers guarantee
    /// these invariants; this rejects a committed document that does not.
    pub fn validate(&self) -> Result<(), StoreError> {
        self.validate_with(true)
    }

    fn validate_legacy(&self) -> Result<(), StoreError> {
        self.validate_with(false)
    }

    fn validate_with(&self, check_result_size: bool) -> Result<(), StoreError> {
        let mut ids = HashSet::new();
        for run in &self.runs {
            if !ids.insert(run.run_id.as_str()) {
                return Err(StoreError::invalid_data(format!(
                    "duplicate run id {}",
                    run.run_id
                )));
            }
            run.validate_with(check_result_size)?;
        }
        Ok(())
    }

    /// Terminal runs whose work is settled and whose report is not pending,
    /// oldest first. A start may expire these for space.
    pub fn settled_terminals(&self) -> Vec<&Run> {
        let mut runs: Vec<&Run> = self
            .runs
            .iter()
            .filter(|run| run.state.is_terminal() && !matches!(run.report, Report::Pending { .. }))
            .collect();
        runs.sort_by(|a, b| {
            a.ended_at
                .as_deref()
                .unwrap_or_default()
                .cmp(b.ended_at.as_deref().unwrap_or_default())
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        runs
    }

    /// The runs a retention pass may remove, oldest first: terminal runs with
    /// no pending report beyond the latest `RETAINED_TERMINAL_RUNS`. The owner
    /// still excludes runs whose work is unsettled and Sessions that are
    /// still referenced.
    pub fn retention_candidates(&self) -> Vec<&Run> {
        let mut terminal: Vec<&Run> = self
            .runs
            .iter()
            .filter(|run| run.state.is_terminal() && !matches!(run.report, Report::Pending { .. }))
            .collect();
        terminal.sort_by(|a, b| {
            b.ended_at
                .as_deref()
                .unwrap_or_default()
                .cmp(a.ended_at.as_deref().unwrap_or_default())
                .then_with(|| b.run_id.cmp(&a.run_id))
        });
        terminal
            .into_iter()
            .skip(RETAINED_TERMINAL_RUNS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
}

impl Run {
    #[cfg(test)]
    fn validate(&self) -> Result<(), StoreError> {
        self.validate_with(true)
    }

    fn validate_with(&self, check_result_size: bool) -> Result<(), StoreError> {
        if self.run_id.is_empty() || self.name.is_empty() || self.cwd.is_empty() {
            return Err(StoreError::invalid_data(
                "run id, name and cwd must be nonempty",
            ));
        }
        if !valid_timestamp(&self.created_at) {
            return Err(StoreError::invalid_data("invalid created_at"));
        }
        if let Some(ended_at) = &self.ended_at
            && !valid_timestamp(ended_at)
        {
            return Err(StoreError::invalid_data("invalid ended_at"));
        }
        if self.state.is_terminal() != self.ended_at.is_some() {
            return Err(StoreError::invalid_data(
                "run state and ended_at do not agree",
            ));
        }
        self.definition
            .validate()
            .map_err(|error| StoreError::invalid_data(format!("run definition: {error}")))?;
        let accepted = self
            .definition
            .accept_parameters(Some(self.params.map()))
            .map_err(|error| StoreError::invalid_data(format!("run parameters: {error}")))?;
        if accepted.map() != self.params.map() {
            return Err(StoreError::invalid_data(
                "run parameters do not match the definition",
            ));
        }

        if (self.policy_cap.is_some() || self.report_to.is_some())
            && self.stages.iter().all(|stage| stage.session_id.is_none())
            && self.report_to.is_none()
        {
            return Err(StoreError::invalid_data(
                "run policy or report address has no stage",
            ));
        }
        if let Some(address) = &self.report_to
            && (address.session_id.is_empty() || address.branch_id.is_empty())
        {
            return Err(StoreError::invalid_data("empty report address"));
        }
        match &self.report {
            Report::None => {}
            Report::Pending {
                submission_id,
                attempt_open: _,
            } => {
                if !self.state.is_terminal()
                    || self.report_to.is_none()
                    || self.state == RunState::Stopped
                {
                    return Err(StoreError::invalid_data(
                        "a pending report requires a terminal, reporting run",
                    ));
                }
                if submission_id.is_empty() {
                    return Err(StoreError::invalid_data("empty report submission id"));
                }
            }
            Report::Delivered | Report::Undeliverable { .. } => {
                if !self.state.is_terminal() || self.report_to.is_none() {
                    return Err(StoreError::invalid_data(
                        "a settled report requires a terminal run with an address",
                    ));
                }
            }
        }
        if self.state == RunState::Stopped && !matches!(self.report, Report::None) {
            return Err(StoreError::invalid_data("a stopped run cannot report"));
        }
        if self.stages.iter().any(|stage| stage.session_id.is_some()) && self.policy_cap.is_none() {
            return Err(StoreError::invalid_data(
                "a launched stage requires the run's policy cap",
            ));
        }
        if check_result_size
            && self
                .result_text
                .as_ref()
                .is_some_and(|text| committed_bytes(text) > MAX_RUN_RESULT_BYTES)
        {
            return Err(StoreError::invalid_data(
                "run result exceeds 64 KiB of committed JSON",
            ));
        }
        self.validate_stages(check_result_size)?;
        if self.log.len() > MAX_LOGS {
            return Err(StoreError::invalid_data("run log exceeds 500 entries"));
        }
        for entry in &self.log {
            if !valid_timestamp(&entry.at) {
                return Err(StoreError::invalid_data("invalid log timestamp"));
            }
            if committed_bytes(&entry.message) > MAX_LOG_MESSAGE_BYTES {
                return Err(StoreError::invalid_data(
                    "log message exceeds 512 bytes of committed JSON",
                ));
            }
        }
        Ok(())
    }

    fn validate_stages(&self, check_result_size: bool) -> Result<(), StoreError> {
        if self.stages.len() > MAX_STAGES {
            return Err(StoreError::invalid_data("a run exceeds 256 stages"));
        }
        let mut ids = BTreeSet::new();
        let mut result_bytes = 0usize;
        for stage in &self.stages {
            if stage.id.is_empty() || !ids.insert(stage.id.as_str()) {
                return Err(StoreError::invalid_data("duplicate or empty stage id"));
            }
            if stage.step > 31 {
                return Err(StoreError::invalid_data("stage step exceeds 31"));
            }
            if stage.state == StageState::Running && stage.input_event_id.is_none() {
                return Err(StoreError::invalid_data(
                    "a running stage requires an input event id",
                ));
            }
            if stage.input_event_id.is_some()
                && (stage.session_id.is_none() || stage.submission_id.is_none())
            {
                return Err(StoreError::invalid_data(
                    "an input event id requires a session and submission id",
                ));
            }
            if let Some(text) = &stage.result_text {
                if !check_result_size || stage.legacy {
                    continue;
                }
                let bytes = committed_bytes(text);
                if bytes > MAX_STAGE_RESULT_BYTES {
                    return Err(StoreError::invalid_data(
                        "stage result exceeds 64 KiB of committed JSON",
                    ));
                }
                result_bytes = result_bytes.saturating_add(bytes);
                if result_bytes > MAX_STAGE_RESULTS_BYTES {
                    return Err(StoreError::invalid_data(
                        "run stage results exceed 512 KiB of committed JSON",
                    ));
                }
            }
            if stage
                .reason
                .as_ref()
                .is_some_and(|reason| committed_bytes(reason) > MAX_STAGE_REASON_BYTES)
            {
                return Err(StoreError::invalid_data(
                    "stage reason exceeds 512 bytes of committed JSON",
                ));
            }
        }
        match &self.definition.execution {
            crate::definition::Execution::Steps { steps } => {
                let expected: Vec<(&str, usize)> = steps
                    .iter()
                    .enumerate()
                    .flat_map(|(step, step_value)| {
                        step_value
                            .stages()
                            .iter()
                            .map(move |stage| (stage.id.as_str(), step))
                    })
                    .collect();
                if expected.len() != self.stages.len()
                    || expected
                        .iter()
                        .zip(&self.stages)
                        .any(|((id, step), stage)| *id != stage.id || *step != stage.step as usize)
                {
                    return Err(StoreError::invalid_data(
                        "a steps run's stages do not match its definition",
                    ));
                }
            }
            crate::definition::Execution::Script { .. } => {
                if self.stages.iter().any(|stage| stage.step != 0) {
                    return Err(StoreError::invalid_data(
                        "a script run's stages must use step 0",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Version3Ref<'a> {
    version: u32,
    runs: &'a [Run],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version3 {
    version: u32,
    runs: Vec<Run>,
}

impl Version3 {
    fn store(self) -> Result<RunStore, StoreError> {
        if self.version != INNER_VERSION {
            return Err(StoreError::invalid_data("inner version mismatch"));
        }
        let store = RunStore { runs: self.runs };
        store.validate()?;
        Ok(store)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version2 {
    version: u32,
    runs: Vec<RunV2>,
}

impl Version2 {
    fn store(self) -> Result<RunStore, StoreError> {
        if self.version != LEGACY_INNER_VERSION {
            return Err(StoreError::invalid_data("inner version mismatch"));
        }
        let mut runs = Vec::with_capacity(self.runs.len());
        for run in self.runs {
            runs.push(run.upgrade()?);
        }
        let store = RunStore { runs };
        store.validate_legacy()?;
        Ok(store)
    }
}

/// One inner-v2 run: its definition is v1, its params are strings and it has
/// no terminal script result. Every other field is the v3 record's.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunV2 {
    run_id: String,
    name: String,
    source: RunSource,
    definition: Value,
    params: Map<String, Value>,
    cwd: String,
    #[serde(default)]
    resource_node: Option<String>,
    #[serde(default)]
    policy_cap: Option<PermissionPolicy>,
    #[serde(default)]
    report_to: Option<ReportTo>,
    started_by: StartedBy,
    created_at: String,
    #[serde(default)]
    ended_at: Option<String>,
    state: RunState,
    stages: Vec<Stage>,
    log: Vec<LogEntry>,
    report: Report,
}

impl RunV2 {
    fn upgrade(self) -> Result<Run, StoreError> {
        let definition = Definition::decode_value(self.definition)
            .map_err(|error| StoreError::invalid_data(format!("inner-v2 definition: {error}")))?;
        if definition.schema != Schema::V1 {
            return Err(StoreError::invalid_data(
                "an inner-v2 run must contain a v1 definition",
            ));
        }
        let params = self
            .params
            .into_iter()
            .map(|(name, value)| match value {
                Value::String(text) => Ok((name, Value::String(text))),
                _ => Err(StoreError::invalid_data(
                    "an inner-v2 run's params must be strings",
                )),
            })
            .collect::<Result<Map<_, _>, _>>()?;
        Ok(Run {
            run_id: self.run_id,
            name: self.name,
            source: self.source,
            definition,
            params: Parameters::from_map(params),
            cwd: self.cwd,
            resource_node: self.resource_node,
            policy_cap: self.policy_cap,
            report_to: self.report_to,
            started_by: self.started_by,
            created_at: self.created_at,
            ended_at: self.ended_at,
            state: self.state,
            stages: self
                .stages
                .into_iter()
                .map(|mut stage| {
                    stage.legacy = true;
                    stage
                })
                .collect(),
            log: self.log,
            report: self.report,
            result_text: None,
        })
    }
}

/// A string's bytes in committed JSON: quotes and backslashes double, and
/// control characters expand to escapes.
pub fn committed_bytes(text: &str) -> usize {
    serde_json::to_string(text).map_or(usize::MAX, |text| text.len())
}

fn valid_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 24
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'.'
        || bytes[23] != b'Z'
    {
        return false;
    }
    if !bytes.iter().enumerate().all(|(index, byte)| {
        matches!(index, 4 | 7 | 10 | 13 | 16 | 19 | 23) || byte.is_ascii_digit()
    }) {
        return false;
    }
    text.parse::<jiff::Timestamp>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v1_definition() -> Value {
        json!({
            "schema": "dim.workflow/v1",
            "name": "review",
            "description": "review",
            "parameters": [{"name": "task", "default": "a task"}],
            "steps": [{"stage": {"id": "analyze", "prompt": "Analyze {{params.task}}"}}]
        })
    }

    fn run(run_id: &str, state: RunState, report: Report) -> Run {
        Run {
            run_id: run_id.into(),
            name: "review".into(),
            source: RunSource::User,
            definition: Definition::decode_value(v1_definition()).unwrap(),
            params: Parameters::from_map([("task".into(), json!("a task"))].into_iter().collect()),
            cwd: "/workspace".into(),
            resource_node: None,
            policy_cap: None,
            report_to: None,
            started_by: StartedBy::Management,
            created_at: "2026-11-30T00:00:00.000Z".into(),
            ended_at: state
                .is_terminal()
                .then(|| "2026-11-30T00:00:01.000Z".into()),
            state,
            stages: vec![Stage {
                id: "analyze".into(),
                step: 0,
                state: if state.is_terminal() {
                    StageState::Completed
                } else {
                    StageState::Waiting
                },
                session_id: None,
                agent_id: None,
                submission_id: None,
                input_event_id: None,
                result_text: state.is_terminal().then(|| "ok".into()),
                reason: None,
                legacy: false,
            }],
            log: Vec::new(),
            report,
            result_text: None,
        }
    }

    #[test]
    fn v3_round_trips() {
        let store = RunStore {
            runs: vec![run("run-a", RunState::Completed, Report::None)],
        };
        let text = store.encode().unwrap();
        let decoded = RunStore::decode(text.as_bytes()).unwrap();
        assert_eq!(decoded, store);
    }

    #[test]
    fn v2_decodes_into_v3_records() {
        let text = json!({
            "version": 2,
            "runs": [{
                "run_id": "run-a",
                "name": "review",
                "source": "user",
                "definition": v1_definition(),
                "params": {"task": "a task"},
                "cwd": "/workspace",
                "started_by": "management",
                "created_at": "2026-11-30T00:00:00.000Z",
                "ended_at": "2026-11-30T00:00:01.000Z",
                "state": "completed",
                "stages": [{
                    "id": "analyze", "step": 0, "state": "completed", "result_text": "ok"
                }],
                "log": [],
                "report": {"state": "none"}
            }]
        })
        .to_string();
        let store = RunStore::decode(text.as_bytes()).unwrap();
        assert_eq!(store.runs[0].run_id, "run-a");
        assert_eq!(store.runs[0].params.get("task"), Some(&json!("a task")));
        let encoded = store.encode().unwrap();
        assert!(encoded.contains("\"version\":3"));
    }

    #[test]
    fn legacy_stage_results_survive_the_first_v3_write() {
        let result = "\\".repeat(64 * 1024);
        let text = json!({
            "version": 2,
            "runs": [{
                "run_id": "run-a",
                "name": "review",
                "source": "user",
                "definition": v1_definition(),
                "params": {"task": "a task"},
                "cwd": "/workspace",
                "started_by": "management",
                "created_at": "2026-11-30T00:00:00.000Z",
                "ended_at": "2026-11-30T00:00:01.000Z",
                "state": "completed",
                "stages": [{
                    "id": "analyze", "step": 0, "state": "completed", "result_text": result
                }],
                "log": [],
                "report": {"state": "none"}
            }]
        })
        .to_string();
        let store = RunStore::decode(text.as_bytes()).unwrap();
        assert!(store.runs[0].stages[0].legacy);
        let encoded = store.encode().unwrap();
        let reopened = RunStore::decode(encoded.as_bytes()).unwrap();
        assert_eq!(reopened, store);
        assert_eq!(
            reopened.runs[0].stages[0].result_text.as_deref(),
            Some(result.as_str())
        );
    }

    #[test]
    fn unknown_versions_are_rejected() {
        for version in [1, 4] {
            let text = json!({"version": version, "runs": []}).to_string();
            assert_eq!(
                RunStore::decode(text.as_bytes()).unwrap_err().code,
                "invalid_data"
            );
        }
    }

    #[test]
    fn duplicate_run_ids_are_rejected() {
        let store = RunStore {
            runs: vec![
                run("same", RunState::Completed, Report::None),
                run("same", RunState::Completed, Report::None),
            ],
        };
        assert!(store.encode().is_err());
    }

    #[test]
    fn pending_reports_require_terminal_addressed_runs() {
        let mut value = run("run-a", RunState::Running, Report::None);
        value.report = Report::Pending {
            submission_id: "workflow:1".into(),
            attempt_open: false,
        };
        assert!(value.validate().is_err());

        let mut value = run("run-a", RunState::Completed, Report::None);
        value.report = Report::Pending {
            submission_id: "workflow:1".into(),
            attempt_open: false,
        };
        assert!(value.validate().is_err());

        value.report_to = Some(ReportTo {
            session_id: "s".into(),
            branch_id: "b".into(),
        });
        assert!(value.validate().is_ok());
    }

    #[test]
    fn steps_runs_must_match_their_definition() {
        let mut value = run("run-a", RunState::Completed, Report::None);
        value.stages[0].id = "other".into();
        assert!(value.validate().is_err());
    }

    #[test]
    fn script_runs_use_step_zero_and_dynamic_stages() {
        let definition = Definition::decode_json(
            br#"{"schema":"dim.workflow/v2","name":"dynamic","description":"d","execution":{"kind":"script","language":"javascript","source":"return 1"}}"#,
        )
        .unwrap();
        let mut value = run("run-a", RunState::Completed, Report::None);
        value.definition = definition;
        value.params = Parameters::from_map(Map::new());
        value.stages[0].step = 0;
        value.result_text = Some("1".into());
        assert!(value.validate().is_ok());

        value.stages[0].step = 1;
        assert!(value.validate().is_err());
    }

    #[test]
    fn result_bounds_are_committed_json_bytes() {
        let mut value = run("run-a", RunState::Completed, Report::None);
        value.stages[0].result_text = Some("\\".repeat(MAX_STAGE_RESULT_BYTES));
        assert!(value.validate().is_err());

        value.stages[0].result_text = Some("x".repeat(MAX_STAGE_RESULT_BYTES - 8));
        assert!(value.validate().is_ok());
    }

    #[test]
    fn retention_keeps_the_latest_terminals() {
        let mut runs = Vec::new();
        for index in 0..(RETAINED_TERMINAL_RUNS + 2) {
            let mut run = run(
                &format!("run-{index:03}"),
                RunState::Completed,
                Report::None,
            );
            run.ended_at = Some(format!("2026-11-30T00:00:{:02}.000Z", index % 60));
            runs.push(run);
        }
        let store = RunStore { runs };
        let expired = store.retention_candidates();
        assert_eq!(expired.len(), 2);
        assert!(expired.iter().all(|run| run.ended_at.is_some()));
    }
}
