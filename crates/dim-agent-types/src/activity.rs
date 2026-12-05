use serde::{Deserialize, Serialize};

/// Live requests held by one owner and the earliest start among them, in Unix milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequestSummary {
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_at: Option<u64>,
}

impl PendingRequestSummary {
    pub fn from_start_times(times: impl Iterator<Item = u64>) -> Self {
        let mut summary = Self::default();
        for time in times {
            summary.include(time);
        }
        summary
    }

    pub fn include(&mut self, started_at: u64) {
        self.count += 1;
        self.oldest_at = Some(
            self.oldest_at
                .map_or(started_at, |oldest| oldest.min(started_at)),
        );
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingExec {
    pub event_id: String,
    #[serde(with = "crate::safe_integer")]
    pub sequence: u64,
    #[serde(with = "crate::safe_integer")]
    pub started_at: u64,
    pub task_id: String,
    pub turn_id: String,
    pub request_id: String,
    pub call_id: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The call's index in a multi-call model response. Absent for a
    /// single-call response or when the response is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingDelegation {
    pub event_id: String,
    #[serde(with = "crate::safe_integer")]
    pub sequence: u64,
    #[serde(with = "crate::safe_integer")]
    pub started_at: u64,
    pub request: crate::CollaborationRequestData,
    pub delivery: Option<crate::CollaborationDelivery>,
    /// The call's index in a multi-call model response. Absent for a
    /// single-call response or when the response is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

/// A background command that ended: its start, as [`PendingExec`] carries
/// it, and the `exec/ended` fact with that fact's time.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinishedExec {
    pub start: PendingExec,
    #[serde(with = "crate::safe_integer")]
    pub ended_at: u64,
    pub end: crate::ExecEndedData,
}

/// A delegation that settled: its request and latest delivery, as
/// [`PendingDelegation`] carries them, and the terminal fact with its time:
/// the `collaboration/result`, or no result when the delivery failed.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinishedDelegation {
    pub start: PendingDelegation,
    #[serde(with = "crate::safe_integer")]
    pub ended_at: u64,
    pub result: Option<crate::CollaborationResultData>,
}

/// Display fields of a terminal delegation on the parent branch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinishedDelegationSummary {
    pub request_event_id: String,
    #[serde(with = "crate::safe_integer")]
    pub started_at: u64,
    #[serde(with = "crate::safe_integer")]
    pub ended_at: u64,
    pub status: FinishedDelegationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FinishedDelegationStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActiveOutput {
    pub request_id: String,
    #[serde(with = "crate::safe_integer")]
    pub text_characters: u64,
    #[serde(with = "crate::safe_integer")]
    pub thinking_characters: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRead {
    pub branch_id: String,
    #[serde(with = "crate::safe_integer")]
    pub through: u64,
    pub call: Option<crate::ToolUseView>,
}
