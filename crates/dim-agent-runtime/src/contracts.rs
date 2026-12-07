use crate::{Branch, Result};
use dim_agent_types::{ModelFailureKind, ModelSelection, PromptScope};
use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::watch;

/// Inputs admitted and not yet consumed by Loop, except one addressed to a
/// handover: that one is held for its turn and never counted.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InputSnapshot {
    /// Inputs held by the queue, released or not, that Loop has not consumed
    /// yet. An input addressed to a handover is never counted.
    pub queued: usize,
}
/// Output of the running model request not yet written to the Timeline.
/// It is display state of one invocation, never rebuilt from events (agent-029).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelProgress {
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    /// Stable identity of the open text block, when one is being produced.
    pub text_part_id: Option<String>,
    /// Stable identity of the open thinking block, when one is being produced.
    pub thinking_part_id: Option<String>,
    /// Unix milliseconds at which the open thinking block started; present
    /// while `thinking_part_id` names it.
    pub thinking_started_at: Option<u64>,
    /// Text of this request not yet published as `step/text`: committed
    /// and unpublished, then received and not yet committed.
    pub text: String,
    /// Unicode scalar values of this request's `step/text` deltas, in
    /// sequence order, that precede `text`.
    pub text_offset: u64,
    /// Thinking of this request not yet published as `step/thinking`:
    /// committed blocks, then the block in progress.
    pub thinking: String,
    /// Unicode scalar values of this request's `step/thinking` deltas, in
    /// sequence order, that precede `thinking`.
    pub thinking_offset: u64,
    /// Started calls whose arguments are not complete, in start order.
    pub tools: Vec<ToolProgress>,
    /// The retry this request is waiting to make, while it sleeps.
    pub retry: Option<RetryProgress>,
}
/// A retry a request is waiting for, shown while it sleeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryProgress {
    /// The attempt about to run, at least 2.
    pub attempt: u8,
    /// The total cap on attempts.
    pub max_attempts: u8,
    /// Unix milliseconds at which the attempt starts.
    pub retry_at_ms: u64,
    pub kind: ModelFailureKind,
    /// The failure's bounded reason.
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolProgress {
    pub call_id: String,
    pub name: String,
    /// Raw argument text received so far.
    pub arguments: String,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LoopPhase {
    /// No unclosed turn.
    #[default]
    Idle,
    /// An unclosed turn.
    Running,
    /// An unclosed turn that has been interrupted.
    Stopping,
}
/// Execution state of one branch, a pure function of Loop's dispatched events.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoopSnapshot {
    pub phase: LoopPhase,
    pub turn_id: Option<String>,
}

pub trait LoopState: Send + Sync + 'static {
    fn state(&self) -> LoopSnapshot;
    fn watch(&self) -> watch::Receiver<LoopSnapshot>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptSourceTarget {
    pub source: String,
    pub scope: PromptScope,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigureUpdate {
    pub sources: Vec<PromptSourceTarget>,
    pub model: Option<ModelSelection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfigureOutcome {
    Unchanged,
    Adopted,
    Superseded,
}

pub trait ConfigureControl: Send + Sync + 'static {
    fn configure(
        self: Arc<Self>,
        update: ConfigureUpdate,
    ) -> BoxFuture<'static, Result<ConfigureOutcome>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRecord {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_point: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_anchor: Option<u64>,
    /// The line's name as its `branch/create` recorded it: its title, or the
    /// first line of its prompt. Absent on the root and on a row written before
    /// the directory carried names.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_point: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_anchor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<dim_agent_types::BranchSource>,
    /// The line's short name: its `branch/create` title, or the first line of
    /// its prompt. The directory row stores it, so a restore reads no creation
    /// body; `None` only for the root and for a row written before the row
    /// carried a name, which a restore names from its creation.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub title: Option<String>,
}

/// Whether a line takes input, is finishing a committed end, or has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BranchDirectoryState {
    /// The line takes input, and its head is live.
    Open,
    /// The line's own `branch/end` is committed and its ended row is not: input
    /// is refused, and its head is still live.
    Ending,
    /// The line has ended: its head and its end event are fixed.
    Ended,
}

/// One line's directory record: its identity, its state, its head and its end.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDirectoryEntry {
    pub info: TimelineInfo,
    /// The published head while open or ending, the fixed head once ended.
    pub head: u64,
    pub state: BranchDirectoryState,
    /// The sequence of the line's own `branch/end`: committed while ending,
    /// recorded once ended.
    pub end_event: Option<u64>,
}

impl From<BranchRecord> for TimelineInfo {
    fn from(record: BranchRecord) -> Self {
        Self {
            id: record.id,
            parent: record.parent,
            branch_point: record.branch_point,
            create_anchor: record.create_anchor,
            source: None,
            title: record.title,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchOptions {
    pub prompt: String,
    pub source: dim_agent_types::BranchSource,
    /// The short name the line is shown by; absent means the first line of
    /// `prompt`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub title: Option<String>,
}

/// One Session's branch directory: its default line and every line it holds,
/// read under one tree lock so the advertised default is never an identity or
/// lifecycle state from before a competing move or end (design §14).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDirectory {
    pub default: String,
    pub lines: Vec<BranchDirectoryEntry>,
}

/// The tree's assembly operations: creating the root line for a new Session,
/// restoring a stored directory, and settling a close. The Session assembly
/// calls them on the tree's own instance; they belong to no data face and no
/// other part sees them (plugin contract §7.1).
///
/// The two reads beside them serve the Session's own maintenance (idle
/// release, close and the assembly check) while the facade's branch reads
/// still exist.
pub trait TimelineLifecycle: Send + Sync + 'static {
    fn begin_close(&self);
    fn restore(&self, branches: Vec<crate::StoredBranch>) -> BoxFuture<'_, Result<()>>;
    fn create_main(&self) -> BoxFuture<'_, Result<()>>;
    fn close(&self) -> BoxFuture<'_, Result<()>>;
    /// `id` if it is published and open, [`AgentError::BranchEnded`] for a
    /// line that ended, and [`AgentError::UnknownBranch`] for an id this
    /// Session never had, all decided under one tree state lock so a
    /// concurrent end cannot read as unknown.
    fn published(&self, id: &str) -> Result<Branch>;
    /// The identities of the lines the tree holds, in directory order.
    fn published_ids(&self) -> Vec<String>;
    /// The fixed head of an ended line, `None` for an open, ending or unknown
    /// one: the flow-test binding reads it where a client reads the directory.
    fn ended_head(&self, id: &str) -> Option<u64>;
}
