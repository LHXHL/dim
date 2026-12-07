//! The delivery history file `scheduler/runs.json` (A.1, A.7): one inner v1
//! JSON document inside the host's `{version, text}` envelope, which
//! [`PluginFiles`] reads and writes.
use crate::document::{canonical_instant, format_instant};
use dim_agent_types::PermissionPolicy;
use dim_app_server::plugin_files::{PluginFileError, PluginFiles, WithLock, WithLockChange};
use jiff::Timestamp;
use rutis::{Ctx, host::CtxHost};
use serde::{Deserialize, Serialize};

pub const RUNS_FILE: &str = "scheduler/runs.json";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct SchedulerError {
    pub code: &'static str,
    pub message: String,
}

impl SchedulerError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn invalid_data(message: impl Into<String>) -> Self {
        Self::new("invalid_data", message)
    }
}

impl From<PluginFileError> for SchedulerError {
    fn from(error: PluginFileError) -> Self {
        match error {
            PluginFileError::InvalidData => Self::invalid_data(error.to_string()),
            PluginFileError::Io(_) => Self::new("io", error.to_string()),
            PluginFileError::Cancelled => Self::new("cancelled", error.to_string()),
            PluginFileError::Rejected { reason, message } => SchedulerError::new(
                match reason.as_str() {
                    "loop_limit" => "loop_limit",
                    "loop_not_found" => "loop_not_found",
                    _ => "invalid_data",
                },
                message,
            ),
            PluginFileError::Unsynced(_) => Self::new("unsynced", error.to_string()),
            PluginFileError::Closed | PluginFileError::InvalidPath => {
                Self::new("service_unavailable", error.to_string())
            }
        }
    }
}

/// A delivery's state (design §2.2). `delivering`, `delivered`, `failed`,
/// `lost` and `missed` are this design's vocabulary; `skipped`, `launching`,
/// `submitted`, `running`, `completed`, `cancelled` and `timed_out` are
/// decoded as they were written before the change (A.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Delivering,
    Delivered,
    Failed,
    Lost,
    Missed,
    Skipped,
    Launching,
    Submitted,
    Running,
    Completed,
    Cancelled,
    TimedOut,
}

impl DeliveryState {
    /// The wire name, as the file and `schedule.history` spell it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Delivering => "delivering",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Lost => "lost",
            Self::Missed => "missed",
            Self::Skipped => "skipped",
            Self::Launching => "launching",
            Self::Submitted => "submitted",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    /// Terminal states carry `ended_at` (A.1).
    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            Self::Delivering | Self::Launching | Self::Submitted | Self::Running
        )
    }
}

/// The launch origin of a delivery written before this change (A.7). A
/// Session named by such a record is launch-owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOrigin {
    Launch,
    Reuse,
}

/// The branch an earlier build reported a run's outcome to (A.1): decoded and
/// preserved, never written by a delivery of this design.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportTo {
    pub session_id: String,
    pub branch_id: String,
}

/// One delivery (A.1): a window's record. New records use §2.2's vocabulary
/// and omit the fields that no longer apply; records written before the
/// change keep their old state names and fields (A.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub run_id: String,
    pub job_id: String,
    /// `manual` or a canonical instant.
    pub window: String,
    pub state: DeliveryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_origin: Option<SessionOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<PermissionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_event_id: Option<String>,
    pub submission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_to: Option<ReportTo>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    /// A launch record whose Session a target-changing save or a delete
    /// released (A.7): it keeps the origin it recorded and no longer carries
    /// deletion authority for that Session.
    #[serde(default, skip_serializing_if = "omitted_when_false")]
    pub released: bool,
    /// The job revision the delivery was due under (A.7): the target-gone
    /// claim a failure carries is valid only against a job that still has
    /// this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_revision: Option<u64>,
}

fn omitted_when_false(value: &bool) -> bool {
    !*value
}

impl Delivery {
    /// Whether the record is a launch window whose Session has a stop time
    /// and therefore a stop timer (§3.2, A.7): a record this design wrote,
    /// with the Session and the stop time the launch recorded, whatever its
    /// state. The timer belongs to the launched Session until retention
    /// removes the record, so a delivery that settled `lost` or `failed`
    /// after its launch keeps it.
    ///
    /// An earlier build's launch records cannot satisfy this: `launching`,
    /// `submitted` and `running` carry no `branch_id` and no `attempts`, the
    /// only states they share with this design's vocabulary are `launching`
    /// and `running`, and `written_here` excludes both, so they stay as
    /// written (A.7). Its `skipped` window carries no Session.
    pub fn has_stop_timer(&self) -> bool {
        self.written_here() && self.deadline_at.is_some() && self.session_id.is_some()
    }

    /// Whether this design wrote the record (A.7). The two writers' state
    /// vocabularies overlap only on `delivering`, `delivered`, `failed`,
    /// `lost` and `missed`, and an earlier build's record in those states
    /// satisfies this design's invariants too, so classifying by shape is
    /// safe: its `launch` records are `launching`, `submitted`, `running`,
    /// `completed`, `cancelled`, `timed_out` or `skipped`, which carry
    /// neither `delivering`/`delivered` nor a `branch_id`, so they fall to
    /// `validate_legacy`; its `session` records do carry the overlapping
    /// states and a `branch_id`, and pass `validate_own` because that path
    /// writes `session_origin` and `policy` together or not at all.
    /// `attempts` is this design's lookup pass alone. `job_revision` is not
    /// evidence: every record an earlier build wrote carries it too.
    fn written_here(&self) -> bool {
        self.branch_id.is_some()
            || self.attempts.is_some()
            || matches!(
                self.state,
                DeliveryState::Delivering | DeliveryState::Delivered
            )
    }

    /// The record invariants of A.1 and A.7. A violation makes the whole file
    /// invalid, so the bytes stay unchanged.
    pub fn validate(&self) -> Result<(), String> {
        let timestamp = |text: &str| canonical_instant(text).is_some();
        if self.released && self.session_origin != Some(SessionOrigin::Launch) {
            return Err(format!(
                "delivery {} releases a record without the launch origin",
                self.run_id
            ));
        }
        if !timestamp(&self.created_at)
            || self
                .deadline_at
                .as_deref()
                .is_some_and(|text| !timestamp(text))
            || self
                .ended_at
                .as_deref()
                .is_some_and(|text| !timestamp(text))
            || (self.window != "manual" && !timestamp(&self.window))
        {
            return Err(format!(
                "delivery {} has a non-canonical timestamp",
                self.run_id
            ));
        }
        if self.submission_id != format!("scheduler:{}", self.run_id) {
            return Err(format!("delivery {} has a foreign submission", self.run_id));
        }
        let consistent = if self.written_here() {
            self.validate_own()
        } else {
            self.validate_legacy()
        };
        if consistent {
            Ok(())
        } else {
            Err(format!("delivery {} is inconsistent", self.run_id))
        }
    }

    /// The invariants of a record this design writes: §2.2's five states, and
    /// the target identity and launch authority each state carries (A.1). A
    /// launch is `delivering` before its Session exists, so the identity and
    /// the authority it observed arrive together and only then.
    fn validate_own(&self) -> bool {
        let named = self.session_id.is_some() == self.branch_id.is_some();
        let authority = self.session_origin.is_some() == self.policy.is_some();
        let has_input = self.input_event_id.is_some();
        let ended = self.ended_at.is_some();
        match self.state {
            DeliveryState::Delivering => named && authority && !has_input && !ended,
            DeliveryState::Delivered => named && authority && has_input && ended,
            DeliveryState::Failed | DeliveryState::Lost => {
                named && authority && !has_input && ended && !self.detail.is_empty()
            }
            DeliveryState::Missed => {
                self.session_id.is_none()
                    && self.branch_id.is_none()
                    && self.session_origin.is_none()
                    && self.policy.is_none()
                    && self.deadline_at.is_none()
                    && !has_input
                    && ended
                    && !self.detail.is_empty()
            }
            _ => false,
        }
    }

    /// The invariants the record was written under before this change
    /// (A.7): a stored record is validated as it was.
    fn validate_legacy(&self) -> bool {
        if self.branch_id.is_some() || self.attempts.is_some() {
            return false;
        }
        let session_fields = [
            self.session_id.is_some(),
            self.session_origin.is_some(),
            self.policy.is_some(),
        ]
        .iter()
        .filter(|present| **present)
        .count();
        let accepted = !matches!(self.state, DeliveryState::Skipped | DeliveryState::Missed);
        let has_input = self.input_event_id.is_some();
        self.state.is_terminal() == self.ended_at.is_some()
            && (!accepted || self.deadline_at.is_some())
            && !(self.state == DeliveryState::Missed && self.deadline_at.is_some())
            && (session_fields == 0 || session_fields == 3)
            && !(matches!(
                self.state,
                DeliveryState::Submitted
                    | DeliveryState::Running
                    | DeliveryState::Completed
                    | DeliveryState::Cancelled
            ) && (!has_input || session_fields != 3))
            && !(self.state == DeliveryState::Launching && has_input)
            && !(self.state == DeliveryState::Missed
                && (session_fields != 0 || has_input || self.report_to.is_some()))
            && !(self.state == DeliveryState::Skipped
                && (has_input
                    || (self.deadline_at.is_none()
                        && (session_fields != 0 || self.report_to.is_some()))))
            && !(has_input && session_fields != 3)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryFile {
    version: u32,
    runs: Vec<Delivery>,
}

/// Decodes the inner text of the file; `None` is a missing file, which holds
/// no deliveries.
fn decode(text: Option<&str>) -> Result<Vec<Delivery>, SchedulerError> {
    let Some(text) = text else {
        return Ok(Vec::new());
    };
    let file: DeliveryFile = serde_json::from_str(text)
        .map_err(|error| SchedulerError::invalid_data(format!("runs.json: {error}")))?;
    if file.version != FORMAT_VERSION {
        return Err(SchedulerError::invalid_data(format!(
            "runs.json has unknown version {}",
            file.version
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for run in &file.runs {
        if !seen.insert(run.run_id.as_str()) {
            return Err(SchedulerError::invalid_data(format!(
                "runs.json repeats run {}",
                run.run_id
            )));
        }
        run.validate().map_err(SchedulerError::invalid_data)?;
    }
    Ok(file.runs)
}

fn encode(runs: Vec<Delivery>) -> String {
    serde_json::to_string(&DeliveryFile {
        version: FORMAT_VERSION,
        runs,
    })
    .expect("delivery records contain only serializable fields")
}

/// Reads the history. A file that is not valid v1 is an error, not an empty
/// history.
pub async fn read(files: &PluginFiles) -> Result<Vec<Delivery>, SchedulerError> {
    let caller =
        Ctx::root().map_err(|_| SchedulerError::invalid_data("scheduler has no runtime"))?;
    let value = files
        .with_lock(
            &caller,
            WithLock {
                name: RUNS_FILE.into(),
            },
            move |current| {
                Box::pin(async move {
                    match decode(current.as_deref()) {
                        Ok(runs) => Ok(Some(WithLockChange {
                            text: None,
                            value: serde_json::to_value(runs)
                                .map_err(|error| PluginFileError::Io(error.to_string()))?,
                        })),
                        Err(error) => Err(PluginFileError::Rejected {
                            reason: "scheduler".into(),
                            message: error.to_string(),
                        }),
                    }
                })
            },
        )
        .await
        .map_err(scheduler_error)?;
    serde_json::from_value(value).map_err(|error| SchedulerError::invalid_data(error.to_string()))
}

fn scheduler_error(error: PluginFileError) -> SchedulerError {
    match error {
        PluginFileError::Rejected { reason, message } => SchedulerError::new(
            match reason.as_str() {
                "loop_limit" => "loop_limit",
                "loop_not_found" => "loop_not_found",
                _ => "invalid_data",
            },
            message,
        ),
        PluginFileError::InvalidData => {
            SchedulerError::invalid_data("the delivery history is not a version 1 record")
        }
        other => SchedulerError::invalid_data(other.to_string()),
    }
}

/// Applies `change` to the history under the file lock. `change` returns
/// whether it modified the runs; an unmodified history is not written back.
pub async fn update<R: Send + 'static>(
    files: &PluginFiles,
    change: impl FnOnce(&mut Vec<Delivery>) -> Result<(bool, R), SchedulerError> + Send + 'static,
) -> Result<R, SchedulerError> {
    let result: std::sync::Arc<std::sync::Mutex<Option<R>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = result.clone();
    let change = std::sync::Arc::new(std::sync::Mutex::new(Some(change)));
    let caller =
        Ctx::root().map_err(|_| SchedulerError::invalid_data("scheduler has no runtime"))?;
    files
        .with_lock(
            &caller,
            WithLock {
                name: RUNS_FILE.into(),
            },
            move |current| {
                let slot = slot.clone();
                let change = change.lock().unwrap().take().expect("one run change");
                Box::pin(async move {
                    let mut runs = match decode(current.as_deref()) {
                        Ok(runs) => runs,
                        Err(error) => {
                            return Err(PluginFileError::Rejected {
                                reason: "scheduler".into(),
                                message: error.to_string(),
                            });
                        }
                    };
                    let (text, value) = match change(&mut runs) {
                        Ok((true, value)) => (Some(encode(runs)), value),
                        Ok((false, value)) => (None, value),
                        Err(error) => {
                            return Err(PluginFileError::Rejected {
                                reason: "scheduler".into(),
                                message: error.to_string(),
                            });
                        }
                    };
                    *slot.lock().unwrap() = Some(value);
                    Ok(Some(WithLockChange {
                        text,
                        value: serde_json::Value::Null,
                    }))
                })
            },
        )
        .await
        .map_err(scheduler_error)?;
    Ok(result.lock().unwrap().take().expect("one run change value"))
}

/// Marks the named records released: each keeps its place, its fields and the
/// `session_origin: launch` it recorded, and stops carrying deletion
/// authority for its Session (A.7). Idempotent; `true` when any record
/// changed. An earlier build's reader refuses a file carrying `released` as
/// invalid data and rewrites nothing (A.7).
pub fn retire_launch_ownership(
    history: &mut [Delivery],
    retire: &std::collections::HashSet<String>,
) -> bool {
    let mut changed = false;
    for run in history {
        if retire.contains(&run.run_id)
            && run.session_origin == Some(SessionOrigin::Launch)
            && !run.released
        {
            run.released = true;
            changed = true;
        }
    }
    changed
}

/// The timestamp field, rendered as the file stores it.
pub fn stamp(instant: Timestamp) -> String {
    format_instant(instant)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record written before this change, with the launch origin and the
    /// new `released` flag.
    fn launch_record() -> Delivery {
        serde_json::from_value(serde_json::json!({
            "run_id": "run-1",
            "job_id": "job-1",
            "window": "2026-01-01T00:00:00.000Z",
            "state": "completed",
            "deadline_at": "2026-01-01T01:00:00.000Z",
            "session_id": "session-1",
            "session_origin": "launch",
            "policy": {"preset": "read-only", "allowedTools": [], "disallowedTools": []},
            "input_event_id": "input-1",
            "submission_id": "scheduler:run-1",
            "created_at": "2026-01-01T00:00:00.000Z",
            "ended_at": "2026-01-01T00:01:00.000Z",
            "detail": "",
            "released": true,
        }))
        .unwrap()
    }

    /// `released` is valid only on a record that recorded the launch origin
    /// (A.7): a legacy launch record carries it, a reused one is invalid.
    #[test]
    fn released_is_valid_only_on_a_launch_origin_record() {
        let record = launch_record();
        assert_eq!(record.session_origin, Some(SessionOrigin::Launch));
        assert_eq!(record.validate(), Ok(()));
        let mut reused = launch_record();
        reused.session_origin = Some(SessionOrigin::Reuse);
        let error = reused.validate().unwrap_err();
        assert!(error.contains("without the launch origin"), "{error}");
        let mut no_origin = launch_record();
        no_origin.session_origin = None;
        let error = no_origin.validate().unwrap_err();
        assert!(error.contains("without the launch origin"), "{error}");
    }
}

#[cfg(test)]
mod code_tests {
    use super::*;

    #[test]
    fn business_codes_survive_the_store_rejection() {
        for code in ["loop_limit", "loop_not_found"] {
            let error = scheduler_error(PluginFileError::Rejected {
                reason: code.into(),
                message: "business refusal".into(),
            });
            assert_eq!(error.code, code);
        }
    }
}
