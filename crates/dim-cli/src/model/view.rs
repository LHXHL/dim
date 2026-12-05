//! The view model: everything the terminal UI knows about a session.
//!
//! These types are owned by the UI. The renderer, the prompts and the panels
//! read them without backend handles. Questions reuse the shared client
//! contract in `question`; the session worker and wire decoder own backend I/O.

/// The cancellation reason used when the terminal user interrupts a turn.
pub const INTERRUPT_REASON: &str = "User interrupted the run.";

/// The kind of one transcript row, as far as drawing is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    UserMessage,
    /// A shell-mode run the user sent to the model (`!command`).
    Shell,
    /// Assistant text that is still arriving.
    StreamingAssistant,
    AssistantMessage,
    Thinking,
    ToolCall,
    /// A `context/compaction-start` and the `context/compaction` that ends it.
    Compaction,
    /// Context a hook injected after the operator's words: drawn as one muted
    /// status row under the message, its body behind the detail setting. Not a
    /// message, so no pick, count or rail reads it.
    HookContext,
    /// A `Stop` hook's follow-up: the input that continued the conversation.
    /// One muted status row where the input was written, with the same detail
    /// setting as a hook's context, and never a message either.
    HookFollowUp,
    /// A member's completed delegation result: a header naming the task and
    /// its Markdown body, folded to a preview unless expanded.
    MemberResult,
    Error,
    Status,
    /// A row kind the UI does not draw specially; it falls back to a status
    /// line.
    #[allow(
        dead_code,
        reason = "constructed only by the lib's test target, so an expectation would be unfulfilled there"
    )]
    Other,
}

impl RowKind {
    /// Rows counted as messages by the history window.
    pub fn is_message(self) -> bool {
        matches!(
            self,
            Self::UserMessage | Self::Shell | Self::AssistantMessage | Self::ToolCall
        )
    }
}

/// How a status row is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowTone {
    Danger,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewRow {
    pub row_id: String,
    /// The progress-only thinking ID replaced by the first durable event.
    pub provisional_id: Option<String>,
    pub kind: RowKind,
    /// Display-only message text or a bounded original thinking excerpt.
    pub display: Option<String>,
    pub text: String,
    /// The revision of `text`: zero at creation, bumped by the projection
    /// whenever a write is not a pure append, so a consumer feeding the
    /// streaming renderers incrementally can tell a retraction from growth.
    pub text_revision: u64,
    pub streaming: bool,
    /// A thought row a scan drew while its tag is open: the text may still
    /// revert to the literal answer when the tag never closes, so a
    /// streaming consumer keeps it in the live region until it settles.
    pub replaceable: bool,
    /// A settled thought: how long it ran, in milliseconds.
    pub elapsed_ms: Option<u64>,
    pub tone: Option<RowTone>,
    pub call_id: Option<String>,
    pub tool_lookup_done: bool,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    /// The model request a tool call came from: the calls of one request are
    /// drawn as one group.
    pub batch: Option<String>,
    /// The outer `codemode` call a child call belongs to; absent for a
    /// top-level call.
    pub parent_call_id: Option<String>,
    /// Work this row stands for that has not settled yet: a tool call
    /// without its result, or a user message the model has not consumed.
    pub pending: bool,
    /// A call that waits on the user (an approval names it, or it is the
    /// question tool itself): it is part of the transcript at once, and the
    /// prompt owns the waiting.
    pub parked: bool,
    pub result_text: Option<String>,
    pub result_is_error: bool,
    pub diff: Option<String>,
    /// A finished command's exit code (the exec tool reports it).
    pub exit_code: Option<i64>,
    /// An `agent` request call: the delegation it started, drawn as a card.
    pub member: Option<Box<MemberCard>>,
    /// A user message: the line's sequence just before it, where a line or
    /// a fork opened from this message cuts (timeline UI §4.1).
    pub cut: Option<u64>,
    /// A line-opened marker: the line it opened, which a pick enters
    /// (timeline UI §4.4).
    pub line: Option<String>,
    /// The user message row this row belongs to: a hook's context is part of
    /// its message's group, so whatever settles the message settles it
    /// (timeline UI §4.8).
    pub parent_row: Option<String>,
    /// A compaction row's state and detail.
    pub compaction: Option<CompactionView>,
    /// A model failure's details, shown when the row is expanded.
    pub failure: Option<FailureDetail>,
    pub reportable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanRecovery {
    Exhausted,
    Expired,
    NoSubscription,
    RenewOrUpgrade,
}

impl PlanRecovery {
    pub fn from_presentation(presentation: &dim_agent_types::ProviderPresentation) -> Option<Self> {
        if presentation.source != "dim_oauth_relay"
            || presentation.action.as_deref() != Some("view_plan")
        {
            return None;
        }
        Some(match presentation.reason.as_str() {
            "quota_exhausted" => Self::Exhausted,
            "subscription_expired" => Self::Expired,
            "no_subscription" => Self::NoSubscription,
            _ => Self::RenewOrUpgrade,
        })
    }
}

/// A model failure as its error row's details print it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureDetail {
    pub plan_recovery: Option<PlanRecovery>,
    pub kind: dim_agent_types::ModelFailureKind,
    pub status: Option<u16>,
    pub provider_code: Option<String>,
    pub request_id: Option<String>,
    pub attempts: u8,
    pub waited_ms: u64,
    pub retry_after_ms: Option<u64>,
    pub cause: Vec<String>,
}

/// A retry a request waits for, as the working line shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryView {
    /// The attempt about to run, at least 2.
    pub attempt: u8,
    pub max_attempts: u8,
    /// Unix milliseconds at which the attempt starts.
    pub retry_at_ms: u64,
    pub kind: dim_agent_types::ModelFailureKind,
    pub reason: Option<String>,
}

/// A context compaction as its transcript row shows it (compaction
/// requirements §4).
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionView {
    pub state: CompactionState,
    pub detail: Option<CompactionDetail>,
    /// A completed compaction's summary text — the strategy's part of what
    /// replaced the cut history — or the reason or error of one that did not
    /// complete.
    pub text: std::sync::Arc<str>,
    /// The parts that keep a completed compaction above its bound, as the
    /// record names them; empty when the record carries no such mark.
    pub insufficient: Vec<CompactionPartSize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionDetail {
    pub event_id: String,
    pub sequence: u64,
    pub state: CompactionDetailState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionDetailState {
    Unloaded,
    Loading,
    Loaded,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompactionTarget {
    pub session_id: String,
    pub branch_id: String,
    pub event_id: String,
    pub sequence: u64,
}

/// One part the record names in a compaction's insufficient-space mark.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionPartSize {
    pub part: CompactionPart,
    pub tokens: f64,
}

/// A part of the context a compaction could not shrink, as the record names
/// it (`insufficientSpace.parts[].part`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionPart {
    SystemPrompt,
    Tools,
    AppendedMessages,
    KeyedBaseline,
    PinnedInputs,
    Digest,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionState {
    /// The strategy was called and its result has not arrived.
    Running,
    Completed,
    Skipped,
    Failed,
    Cancelled,
}

/// A delegation in its leader's transcript, with what this client observed
/// of its member. The outcome comes only from the leader's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberCard {
    pub task: TaskView,
    pub prompt: String,
    /// Member activity, not a claim about the model that ran this task: an
    /// ended card keeps the last observation made while it ran.
    pub model: Option<String>,
    pub activity: Option<String>,
    /// None until this client observes the member.
    pub observation: Option<MemberConversationState>,
}

/// One line of the Session, as the lines panel lists it (design §14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineView {
    pub id: String,
    /// The line it was opened from; `None` for `main`.
    pub parent: Option<String>,
    /// The first line of the purpose it was opened with.
    pub purpose: String,
    pub state: LineState,
    /// The running state the daemon last reported for this line; `None`
    /// until it reports one. Readiness and busy both come from here.
    pub running: Option<bool>,
    /// The parent's sequence the line was cut at, once a creation or a
    /// directory row names it, whether or not its count is known; the line
    /// list orders siblings by it. `None` for `main`.
    pub branch_point: Option<u64>,
    /// Where it was cut from its parent and how many messages it inherits;
    /// `None` while the count is unknown.
    pub cut: Option<LineCut>,
}

/// Where a line was cut from its parent (timeline UI §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCut {
    /// The parent's sequence the line inherits through.
    pub sequence: u64,
    /// User messages in the parent's history by then, its inherited ones
    /// included: the cut reads "after message N".
    pub messages: usize,
}

/// How a line stands (design §14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineState {
    /// `main`: the interaction surface, never ended.
    Main,
    /// A turn runs on the line.
    Working,
    /// Open, with no turn running.
    Waiting,
    /// The directory reports an ended branch without its terminal event.
    Ended,
    /// It ended itself through the branch tool.
    EndedItself,
    /// Another issuer ended it: a host operation or the user.
    EndedByOperation,
    /// An ancestor's end ended it; the ancestor's id.
    EndedWith(String),
    /// The tree could not build it.
    CreationFailed,
}

/// A tool call that asks the user for permission.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalView {
    pub member: Option<
        Result<dim_agent_types::MemberApprovalDescriptorView, crate::member_approval::DetailError>,
    >,
    pub request_id: String,
    pub branch_id: String,
    pub reason: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    /// The simple command an "always" answer would save an allow rule for,
    /// when the daemon keeps command rules.
    pub always: Option<String>,
}

/// A message not yet consumed by the model, held or already applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    pub held: bool,
    pub recallable: bool,
    /// Presentation of an image message; never restored into a draft.
    pub display: Option<String>,
}

/// Work of the session that runs apart from the turn: a command the `exec`
/// tool moved to the background, a member agent on a delegated task, or a
/// Workflow run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    /// The Timeline event that started the command or delegation, or the
    /// Workflow run ID.
    pub id: String,
    pub branch_id: String,
    pub kind: TaskKind,
    pub label: String,
    pub command: Option<String>,
    /// The member Agent's name, or its id until `agent.list` names it.
    pub agent: Option<String>,
    /// An existing native Agent that `agent.list` can name.
    pub agent_id: Option<String>,
    pub started_at: u64,
    /// The model request and call that dispatched it, with its start event's
    /// sequence; a Workflow run has none.
    pub dispatch: Option<Dispatch>,
    pub finished: Option<TaskFinish>,
}

/// Where a command or delegation was dispatched: the list orders tasks by
/// it, so finishing never moves a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    pub request_id: String,
    pub call_id: String,
    /// The call's index in its model response, when that response was read.
    pub position: Option<u32>,
    pub sequence: u64,
}

/// How a task ended, as the owner that ended it classified it: a stop is not
/// a failure, so the three outcomes stay distinct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFinish {
    pub at: u64,
    /// The owner's own status name, which the panel and a card show.
    pub status: &'static str,
    pub outcome: TaskOutcome,
    /// Whether a read of recorded events produced this finish rather than the
    /// live event stream: a replayed end is history, not news.
    pub replayed: bool,
    pub text: String,
    pub exit_code: Option<i64>,
}

impl TaskFinish {
    pub fn failed(&self) -> bool {
        self.outcome == TaskOutcome::Failed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskTarget {
    pub branch_id: String,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutputState {
    Loading,
    Live,
    Unavailable,
    Unsupported,
    ReadError(String),
    Finished {
        status: &'static str,
        outcome: TaskOutcome,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberConversationState {
    Loading,
    Live,
    ReadError(String),
    Closed,
}

/// Whether the shown line has history older than the loaded window, and
/// whether an earlier read for it is requested or in flight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Earlier {
    /// The shown line's first event is loaded, or no window has loaded yet:
    /// nothing earlier to read.
    #[default]
    AtStart,
    /// Older history exists and is not loaded.
    Unread,
    /// An earlier read is requested or in flight. It follows `Unread` only.
    Reading,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskKind {
    /// Read and stopped on the originating branch.
    Command(TaskTarget),
    Member(MemberTarget),
    /// A run of the optional Workflow package, by its run ID.
    Workflow(Box<WorkflowView>),
}

/// Who carries out a delegation, as its delivery fact says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberTarget {
    /// Requested; the actual member is known only after successful delivery.
    Starting,
    /// A native member Session: what attach, history and stop address.
    Session(String),
    /// A provider member (its Agent ID holds `:`): its member ID is opaque,
    /// never a Session to observe or stop.
    Provider,
}

/// The task view's control request for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowAction {
    Pause,
    Resume,
    Stop,
}

impl WorkflowAction {
    /// The `workflow.control` action name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
        }
    }

    /// The row's word while the request awaits its reply.
    pub fn pending(self) -> &'static str {
        match self {
            Self::Pause => "Pausing",
            Self::Resume => "Resuming",
            Self::Stop => "Stopping",
        }
    }
}

/// The last stored run the owner returned for this Session, with the page of
/// activities that read carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowView {
    pub run: crate::wire::WorkflowRun,
    pub activities: Vec<crate::wire::WorkflowActivity>,
    /// The run has more activities than this page holds.
    pub activities_truncated: bool,
    /// How many activities the run has.
    pub activities_total: u32,
    /// The owner no longer returns the run; the record is the last observed.
    pub unavailable: bool,
    /// A control request awaits its reply.
    pub pending: Option<WorkflowAction>,
}

/// How far the Session's Workflow runs are known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WorkflowInventory {
    /// The connection offers no `workflow.status`.
    #[default]
    Absent,
    Ready,
    /// Reads stopped after an error; `observed` when some read succeeded.
    Failed {
        error: String,
        observed: bool,
    },
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoopCount {
    #[default]
    Hidden,
    Known(usize),
    Unavailable,
}

/// The session as the screen draws it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewSnapshot {
    pub session_id: String,
    /// Private attachment identity; reopening a panel keeps it.
    pub projection_id: u64,
    /// Starts over when rows already shown stop being append-only: an
    /// `/earlier` page prepending older history can extend the head of a row
    /// a streaming planner already consumed, so the planner re-validates
    /// instead of trusting the prefix (see `StreamPlanner::plan`).
    pub stream_revision: u64,
    /// The shown line's history has loaded: its transcript can be laid out.
    pub history_complete: bool,
    /// The shown line's first window could not be read, with the reason; the
    /// line draws it instead of a transcript until the line is opened again.
    /// `None` while the window loads, after it loads, and when only a later
    /// read (an inventory refresh or an `/earlier` page) failed;
    /// `history_complete` separates the first case from the other two.
    pub window_error: Option<String>,
    /// Whether history older than the loaded window exists, and whether an
    /// earlier read is in flight; `/earlier`, PageUp at the drawn top and the
    /// load-more row act on it.
    pub earlier: Earlier,
    /// Shared with the worker's projection: publishing copies pointers.
    pub rows: Vec<std::sync::Arc<ViewRow>>,
    pub running: bool,
    /// The first message the user sent on `main`: the window title's topic
    /// until the Session has a stored title (`ui::title`), whichever line is
    /// shown.
    pub main_topic: Option<String>,
    /// The Session's stored title, when it has a real one: the window
    /// title's topic in place of `main_topic` (`ui::title`).
    pub session_title: Option<String>,
    pub approvals: Vec<ApprovalView>,
    pub questions: Vec<crate::question::Call>,
    /// Oldest first.
    pub queued: Vec<QueuedInput>,
    /// Unfinished tasks followed by the latest 50 terminal facts.
    pub tasks: Vec<TaskView>,
    /// Running or waiting Scheduler loops on the shown branch.
    pub active_loops: LoopCount,
    /// Native Agent identities whose shared name lookup has not settled.
    pub pending_agent_names: Vec<String>,
    pub task_history_loading: usize,
    pub task_history_errors: Vec<String>,
    pub workflow: WorkflowInventory,
    /// The connection offers `workflow.control`.
    pub workflow_control: bool,
    /// The newest turn that ended on main: its sequence and how it ended.
    pub ended: Option<(u64, TurnEnd)>,
    /// `main` followed by this Session's lines, as the lines panel lists them.
    pub lines: Vec<LineView>,
    pub unread_lines: std::collections::BTreeSet<String>,
    /// The line the Session's conversation is on (design §4): the lines panel
    /// marks it and refuses to end it or an ancestor of it.
    pub default_branch_id: String,
    pub focus: String,
    /// The line opened beside the shown one, while its panel is open.
    pub side: Option<SideLine>,
    /// The goal in force on the shown line, folded from its events (Goal
    /// §A.3); none when the line has no goal.
    pub goal: Option<crate::goal::Goal>,
    /// The retry the running request waits for, while it sleeps.
    pub retry: Option<RetryView>,
}

/// A line the side panel follows (timeline UI §4.7).
#[derive(Debug, Clone, PartialEq)]
pub struct SideLine {
    pub id: String,
    pub purpose: String,
    pub state: LineState,
    /// Its transcript, shared with the worker's projection.
    pub rows: Vec<std::sync::Arc<ViewRow>>,
}
