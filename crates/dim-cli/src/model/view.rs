pub const INTERRUPT_REASON: &str = "User interrupted the run.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    UserMessage,
    Shell,
    StreamingAssistant,
    AssistantMessage,
    Thinking,
    ToolCall,
    Compaction,
    HookContext,
    HookFollowUp,
    MemberResult,
    Error,
    Status,
    #[allow(
        dead_code,
        reason = "constructed only by the lib's test target, so an expectation would be unfulfilled there"
    )]
    Other,
}

impl RowKind {
    pub fn is_message(self) -> bool {
        matches!(
            self,
            Self::UserMessage | Self::Shell | Self::AssistantMessage | Self::ToolCall
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowTone {
    Danger,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewRow {
    pub row_id: String,
    pub branch_id: Option<String>,
    pub provisional_id: Option<String>,
    pub kind: RowKind,
    pub display: Option<String>,
    pub text: String,
    pub text_revision: u64,
    pub streaming: bool,
    pub replaceable: bool,
    pub elapsed_ms: Option<u64>,
    pub tone: Option<RowTone>,
    pub call_id: Option<String>,
    pub tool_lookup_done: bool,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub batch: Option<String>,
    pub parent_call_id: Option<String>,
    pub pending: bool,
    pub parked: bool,
    pub result_text: Option<String>,
    pub result_is_error: bool,
    pub diff: Option<String>,
    pub exit_code: Option<i64>,
    pub member: Option<Box<MemberCard>>,
    pub cut: Option<u64>,
    pub line: Option<String>,
    pub parent_row: Option<String>,
    pub compaction: Option<CompactionView>,
    pub failure: Option<FailureDetail>,
    pub reportable: bool,
    pub review: Option<ToolReviewBadge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolReviewBadge {
    AutoApproved,
    AutoDenied,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryView {
    pub attempt: u8,
    pub max_attempts: u8,
    pub retry_at_ms: u64,
    pub kind: dim_agent_types::ModelFailureKind,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompactionView {
    pub state: CompactionState,
    pub detail: Option<CompactionDetail>,
    pub text: std::sync::Arc<str>,
    pub missing_sections: Vec<String>,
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
    pub inherited: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompactionPartSize {
    pub part: CompactionPart,
    pub tokens: f64,
}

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
    Running,
    Completed,
    Fallback,
    Skipped,
    Failed,
    Cancelled,
}

impl CompactionState {
    pub fn completed(strategy: &str) -> Self {
        if strategy == "fallback" {
            Self::Fallback
        } else {
            Self::Completed
        }
    }

    pub fn is_completed(self) -> bool {
        matches!(self, Self::Completed | Self::Fallback)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberCard {
    pub task: TaskView,
    pub prompt: String,
    pub model: Option<String>,
    pub activity: Option<String>,
    pub observation: Option<MemberConversationState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineView {
    pub id: String,
    pub parent: Option<String>,
    pub title: Option<String>,
    pub purpose: String,
    pub state: LineState,
    pub running: Option<bool>,
    pub branch_point: Option<u64>,
    pub cut: Option<LineCut>,
}

impl LineView {
    pub fn label(&self) -> Option<&str> {
        line_label(self.title.as_deref(), &self.purpose)
    }
}

pub(crate) fn line_label<'a>(title: Option<&'a str>, purpose: &'a str) -> Option<&'a str> {
    title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .or_else(|| {
            purpose
                .lines()
                .next()
                .map(str::trim)
                .filter(|purpose| !purpose.is_empty())
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCut {
    pub sequence: u64,
    pub messages: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineState {
    Main,
    Working,
    Waiting,
    Ended,
    EndedItself,
    EndedByOperation,
    EndedWith(String),
    CreationFailed,
    CreationInterrupted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalView {
    pub member: Option<
        Result<
            dim_agent_types::MemberApprovalDescriptorView,
            crate::model::member_approval::DetailError,
        >,
    >,
    pub request_id: String,
    pub branch_id: String,
    pub reason: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    pub always: Option<String>,
    pub env: Option<String>,
    pub grant: Option<dim_agent_types::grant::SessionGrant>,
}

fn same_display_path(requested: &str, resolved: &str) -> bool {
    if requested == resolved {
        return true;
    }
    let drive_path = |path: &str| {
        matches!(
            path.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\' | b'/', ..]
        )
    };
    if resolved.starts_with(r"\\") || drive_path(resolved) {
        let requested = dim_agent_capabilities::host_platform::strip_windows_verbatim(requested);
        let normalize = |path: &str| path.replace('\\', "/").to_lowercase();
        let requested = normalize(&requested);
        return (requested.starts_with("//") || drive_path(&requested))
            && std::path::Path::new(&requested) == std::path::Path::new(&normalize(resolved));
    }
    let keep = |part: &&str| !part.is_empty() && *part != ".";
    requested.starts_with('/') == resolved.starts_with('/')
        && requested
            .split('/')
            .filter(keep)
            .eq(resolved.split('/').filter(keep))
}

pub(crate) fn resolved_grant_path(
    input_path: Option<&str>,
    grant: Option<&dim_agent_types::grant::SessionGrant>,
) -> Option<String> {
    let grant = grant?;
    let raw = grant.path.to_string_lossy();
    let resolved = dim_agent_capabilities::host_platform::strip_windows_verbatim(&raw);
    if resolved.is_empty() {
        return None;
    }
    if input_path.is_some_and(|path| same_display_path(path, &resolved)) {
        return None;
    }
    Some(resolved)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    pub held: bool,
    pub recallable: bool,
    pub display: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    pub id: String,
    pub branch_id: String,
    pub kind: TaskKind,
    pub label: String,
    pub command: Option<String>,
    pub agent: Option<String>,
    pub agent_id: Option<String>,
    pub started_at: u64,
    pub dispatch: Option<Dispatch>,
    pub finished: Option<TaskFinish>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    pub request_id: String,
    pub call_id: String,
    pub position: Option<u32>,
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFinish {
    pub at: u64,
    pub status: &'static str,
    pub outcome: TaskOutcome,
    pub replayed: bool,
    pub text: String,
    pub exit_code: Option<i64>,
}

impl TaskFinish {
    pub fn failed(&self) -> bool {
        self.outcome == TaskOutcome::Failed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Earlier {
    #[default]
    AtStart,
    Unread,
    Reading,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskKind {
    Command(TaskTarget),
    Member(MemberTarget),
    Workflow(Box<WorkflowView>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberTarget {
    Starting,
    Session(String),
    Provider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowAction {
    Pause,
    Resume,
    Stop,
}

impl WorkflowAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
        }
    }

    pub fn pending(self) -> &'static str {
        match self {
            Self::Pause => "Pausing",
            Self::Resume => "Resuming",
            Self::Stop => "Stopping",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowView {
    pub run: crate::wire::WorkflowRun,
    pub activities: Vec<crate::wire::WorkflowActivity>,
    pub activities_truncated: bool,
    pub activities_total: u32,
    pub unavailable: bool,
    pub pending: Option<WorkflowAction>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WorkflowInventory {
    #[default]
    Absent,
    Ready,
    Failed {
        error: String,
        observed: bool,
    },
}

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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewSnapshot {
    pub session_id: String,
    pub projection_id: u64,
    pub stream_revision: u64,
    pub history_complete: bool,
    pub window_error: Option<String>,
    pub earlier: Earlier,
    pub rows: Vec<std::sync::Arc<ViewRow>>,
    pub running: bool,
    pub main_topic: Option<String>,
    pub session_title: Option<String>,
    pub approvals: Vec<ApprovalView>,
    pub questions: Vec<crate::model::question::Call>,
    pub queued: Vec<QueuedInput>,
    pub tasks: Vec<TaskView>,
    pub active_loops: LoopCount,
    pub pending_agent_names: Vec<String>,
    pub task_history_loading: usize,
    pub task_history_errors: Vec<String>,
    pub workflow: WorkflowInventory,
    pub workflow_control: bool,
    pub branch_create_title: bool,
    pub ended: Option<(u64, TurnEnd)>,
    pub lines: Vec<LineView>,
    pub unread_lines: std::collections::BTreeSet<String>,
    pub default_branch_id: String,
    pub focus: String,
    pub focus_reset_revision: u64,
    pub side: Option<SideLine>,
    pub goal: Option<crate::model::goal::Goal>,
    pub retry: Option<RetryView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SideLine {
    pub id: String,
    pub title: Option<String>,
    pub purpose: String,
    pub state: LineState,
    pub rows: Vec<std::sync::Arc<ViewRow>>,
}

impl SideLine {
    pub fn label(&self) -> Option<&str> {
        line_label(self.title.as_deref(), &self.purpose)
    }
}
