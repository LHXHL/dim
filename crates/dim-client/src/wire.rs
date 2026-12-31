use crate::Result;
use dim_agent_types::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactParams<'a> {
    pub session_id: &'a str,
    pub branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<&'a str>,
}

pub struct Event {
    pub id: String,
    pub sequence: u64,
    pub create_at: u64,
    pub parent_call_id: Option<String>,
    pub content: EventContent,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventNotice {
    pub session_id: String,
    pub branch_id: String,
    pub event: Event,
    pub usage_source: Option<UsageSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayNotice {
    pub session_id: String,
    pub branch_id: String,
    pub item: Event,
}

impl From<DisplayNotice> for EventNotice {
    fn from(notice: DisplayNotice) -> Self {
        Self {
            session_id: notice.session_id,
            branch_id: notice.branch_id,
            event: notice.item,
            usage_source: None,
        }
    }
}
#[derive(Clone, Deserialize)]
pub struct Configuration {
    pub provider_id: String,
    #[serde(default)]
    pub catalog_provider_id: Option<String>,
    pub model_id: String,
    #[serde(default)]
    pub capability_snapshot: Option<Box<ModelCapabilitySnapshot>>,
    #[serde(default)]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(default)]
    pub auto_compact_window: Option<u64>,
    #[serde(default)]
    pub auto_compact_window_explicit: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptedConfiguration {
    pub branch_id: String,
    pub through: u64,
    pub configuration: Option<AdoptedModel>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptedModel {
    pub model: dim_agent_types::ModelId,
    #[serde(default)]
    pub catalog_provider_id: Option<String>,
    #[serde(default)]
    pub capability_snapshot: Option<Box<dim_agent_types::ModelCapabilitySnapshot>>,
    #[serde(default)]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(default)]
    pub auto_compact_window: Option<u64>,
    #[serde(default)]
    pub auto_compact_window_explicit: bool,
}
impl From<AdoptedModel> for Configuration {
    fn from(adopted: AdoptedModel) -> Self {
        Self {
            provider_id: adopted.model.provider_id,
            catalog_provider_id: adopted.catalog_provider_id,
            model_id: adopted.model.model_id,
            capability_snapshot: adopted.capability_snapshot,
            model_preferences: adopted.model_preferences,
            auto_compact_window: adopted.auto_compact_window,
            auto_compact_window_explicit: adopted.auto_compact_window_explicit,
        }
    }
}
pub struct DeletedInput {
    pub input_id: String,
    pub replaced_by: Option<String>,
}

pub enum EventContent {
    BranchDefault(BranchDefaultData),
    BranchCreate(BranchCreateData),
    BranchStart(BranchStartData),
    BranchCreateFailed(BranchCreateFailedData),
    BranchEnd(BranchEndData),
    BranchEnded(BranchEndedData),
    SessionForked(SessionForkedData),
    Configuration(Configuration),
    Input(InputMessageData),
    InputApplied(InputAppliedData),
    InputDeleted(DeletedInput),
    StopInterrupt,
    TurnEnd(TurnEndData),
    ExecStarted(ExecStartedData),
    ExecEnded(ExecEndedData),
    CollaborationRequest(CollaborationRequestData),
    CollaborationDelivered(CollaborationDeliveredData),
    CollaborationResult(CollaborationResultData),
    PermissionChanged(PermissionChangedData),
    ModelStart(ModelStartData),
    Thinking(ThinkingData),
    SettledThinking(ThinkingData, u64),
    Text(TextData),
    ToolUse(ToolUseView),
    ToolCall(Box<ToolCallBatchView>),
    ToolCompleted(Box<ToolCompletedData>),
    ToolResult(Box<ToolResultData>),
    ModelEnd(Box<ModelOutputEndData>),
    InputConsumed(InputConsumedData),
    InputWithdraw(InputWithdrawData),
    TurnStart(TurnStartData),
    ModelUsage(ModelUsageData),
    ToolUseStart(ToolUseStartView),
    ToolStart(ToolStartData),
    Compact,
    CompactionStart(ContextCompactionStartData),
    Compaction(ContextCompactionData),
    CompactionSummary(CompactionSummary),
    AutoReviewDecision(AutoReviewDecision),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoReviewDecision {
    #[serde(default)]
    pub call_id: Option<String>,
    pub tool_name: String,
    pub outcome: String,
    pub reason: String,
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default)]
            id: String,
            sequence: u64,
            create_at: u64,
            #[serde(default)]
            parent_call_id: Option<String>,
            #[serde(default)]
            title: Option<String>,
            r#type: String,
            name: String,
            #[serde(rename = "replacedBy")]
            replaced_by: Option<String>,
            #[serde(default, rename = "missingSections")]
            missing_sections: Vec<String>,
            data: serde_json::Value,
        }
        let wire = Wire::deserialize(deserializer)?;
        if wire.sequence > JS_MAX_SAFE_INTEGER {
            return Err(serde::de::Error::custom(
                "Event sequence exceeds the protocol range",
            ));
        }
        let content = match (wire.r#type.as_str(), wire.name.as_str()) {
            ("display", "compaction") => {
                let mut summary: CompactionSummary =
                    serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?;
                summary.missing_sections = wire.missing_sections;
                EventContent::CompactionSummary(summary)
            }
            ("branch", "default") => EventContent::BranchDefault(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("branch", "create") => {
                let mut data: BranchCreateData =
                    serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?;
                data.title = wire.title.or(data.title);
                EventContent::BranchCreate(data)
            }
            ("branch", "start") => EventContent::BranchStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("branch", "create-failed") => EventContent::BranchCreateFailed(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("branch", "end") => EventContent::BranchEnd(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("branch", "ended") => EventContent::BranchEnded(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("session", "forked") => EventContent::SessionForked(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("context", "configured") => EventContent::Configuration(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("input", "message") => EventContent::Input(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("input", "applied") => EventContent::InputApplied(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("input", "deleted") => {
                let data: InputDeletedData =
                    serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?;
                EventContent::InputDeleted(DeletedInput {
                    input_id: data.input_id,
                    replaced_by: wire.replaced_by,
                })
            }
            ("stop", "interrupt") => EventContent::StopInterrupt,
            ("turn", "end") => EventContent::TurnEnd(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("exec", "started") => EventContent::ExecStarted(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("exec", "ended") => EventContent::ExecEnded(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("collaboration", "request") => EventContent::CollaborationRequest(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("collaboration", "delivered") => EventContent::CollaborationDelivered(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("collaboration", "result") => EventContent::CollaborationResult(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("permission", "changed") => EventContent::PermissionChanged(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "model-start") => EventContent::ModelStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "thinking") => EventContent::Thinking(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "text") => EventContent::Text(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-use") => EventContent::ToolUse(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-call") => EventContent::ToolCall(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-completed") => EventContent::ToolCompleted(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-result") => EventContent::ToolResult(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "model-output-end") => EventContent::ModelEnd(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("input", "consumed") => EventContent::InputConsumed(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("input", "withdraw") => EventContent::InputWithdraw(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("turn", "start") => EventContent::TurnStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("model", "usage") => EventContent::ModelUsage(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-use-start") => EventContent::ToolUseStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("step", "tool-start") => EventContent::ToolStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("context", "compact") => EventContent::Compact,
            ("context", "compaction-start") => EventContent::CompactionStart(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("context", "compaction") => EventContent::Compaction(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            ("auto-review", "decision") => EventContent::AutoReviewDecision(
                serde_json::from_value(wire.data).map_err(serde::de::Error::custom)?,
            ),
            _ => EventContent::Other,
        };
        Ok(Self {
            id: wire.id,
            sequence: wire.sequence,
            create_at: wire.create_at,
            parent_call_id: wire.parent_call_id,
            content,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: Option<String>,
    pub thinking_part_id: Option<String>,
    pub text: String,
    pub text_offset: u64,
    pub thinking: String,
    pub thinking_offset: u64,
    #[serde(default)]
    pub thinking_delta: Option<String>,
    #[serde(default)]
    pub thinking_base_length: Option<u64>,
    pub thinking_started_at: Option<u64>,
    pub retry: Option<RetryProgress>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryProgress {
    pub attempt: u8,
    pub max_attempts: u8,
    pub retry_at_ms: u64,
    pub kind: ModelFailureKind,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub events: Vec<Value>,
    pub through: u64,
    next_after: u64,
    done: bool,
}
impl History {
    pub fn next(&self, after: u64, through: Option<u64>) -> Result<Option<u64>> {
        if through.is_some_and(|through| through != self.through)
            || self.through > dim_agent_types::JS_MAX_SAFE_INTEGER
            || self.next_after < after
            || self.next_after > self.through
            || !self.done && self.next_after == after
        {
            return Err("Invalid history page cursor".into());
        }
        for event in &self.events {
            let sequence = event["sequence"]
                .as_u64()
                .ok_or("Invalid history event sequence")?;
            if sequence <= after || sequence > self.next_after {
                return Err("History event is outside its page".into());
            }
        }
        if !self.done {
            return Ok(Some(self.next_after));
        }
        if self.next_after != self.through {
            return Err("History ended before its fixed watermark".into());
        }
        Ok(None)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryWindow {
    pub events: Vec<Value>,
    pub through: u64,
    pub next_before: Option<u64>,
    next_after: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayPage {
    pub items: Vec<Value>,
    pub through: u64,
    pub next_before: Option<u64>,
    next_after: u64,
    done: bool,
}

impl DisplayPage {
    pub fn done(&self) -> bool {
        self.done
    }
}

impl From<DisplayPage> for HistoryWindow {
    fn from(page: DisplayPage) -> Self {
        Self {
            events: page.items,
            through: page.through,
            next_before: page.next_before,
            next_after: page.next_after,
        }
    }
}

impl From<DisplayPage> for History {
    fn from(page: DisplayPage) -> Self {
        Self {
            events: page.items,
            through: page.through,
            next_after: page.next_after,
            done: page.done,
        }
    }
}

impl HistoryWindow {
    pub fn next(&self, before: Option<u64>, through: Option<u64>) -> Result<Option<u64>> {
        if self.through > JS_MAX_SAFE_INTEGER
            || through.is_some_and(|head| head != self.through)
            || self.next_after > self.through
            || self.next_before.is_some_and(|first| {
                first == 0
                    || first > self.next_after
                    || before.is_some_and(|before| first >= before)
            })
            || !self.events.is_empty() && self.next_before.is_none()
        {
            return Err("Invalid backward history cursor".into());
        }
        let mut previous = None;
        for event in &self.events {
            let sequence = event["sequence"]
                .as_u64()
                .ok_or("Invalid history event sequence")?;
            if previous.is_some_and(|previous| sequence <= previous)
                || self.next_before.is_some_and(|first| sequence < first)
                || sequence > self.next_after
                || before.is_some_and(|before| sequence >= before)
            {
                return Err("History event is outside its backward page".into());
            }
            previous = Some(sequence);
        }
        Ok(self.next_before.filter(|before| *before > 1))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchCursor {
    pub branch_id: String,
    pub sequence: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attached {
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub default_branch: Option<BranchCursor>,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub model: Option<dim_agent_types::ModelId>,
    #[serde(default)]
    pub catalog_provider_id: Option<String>,
    #[serde(default)]
    pub capability_snapshot: Option<Box<dim_agent_types::ModelCapabilitySnapshot>>,
    #[serde(default)]
    pub model_preferences: Option<dim_agent_types::ModelPreferences>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_revision: u64,
    #[serde(default)]
    pub title_source: Option<String>,
    #[serde(default)]
    pub auto_compact_window: Option<u64>,
    #[serde(default)]
    pub auto_compact_window_explicit: bool,
    #[serde(default)]
    pub agent_id: Option<String>,
}
impl Attached {
    pub fn configuration(&self) -> Option<Configuration> {
        self.model.as_ref().map(|model| Configuration {
            provider_id: model.provider_id.clone(),
            catalog_provider_id: self.catalog_provider_id.clone(),
            model_id: model.model_id.clone(),
            capability_snapshot: self.capability_snapshot.clone(),
            model_preferences: self.model_preferences.clone(),
            auto_compact_window: self.auto_compact_window,
            auto_compact_window_explicit: self.auto_compact_window_explicit,
        })
    }
}

pub fn resume_cursor(
    default_branch: Option<&BranchCursor>,
    sequence: u64,
    line: &str,
) -> Option<u64> {
    match default_branch {
        Some(cursor) => (cursor.branch_id == line).then_some(cursor.sequence),
        None => (line == dim_agent_types::ROOT_BRANCH_ID).then_some(sequence),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestions {
    pub branch_id: String,
    pub through: u64,
    pub batches: Vec<dim_agent_types::PendingQuestionBatch>,
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingInputs {
    pub branch_id: String,
    pub through: u64,
    pub inputs: Vec<dim_agent_types::PendingInput>,
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTasks {
    pub branch_id: String,
    pub through: u64,
    pub tasks: Vec<dim_agent_types::PendingExec>,
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDelegations {
    pub branch_id: String,
    pub through: u64,
    pub requests: Vec<dim_agent_types::PendingDelegation>,
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishedTasks {
    pub branch_id: String,
    pub through: u64,
    pub tasks: Vec<dim_agent_types::FinishedExec>,
    #[serde(default)]
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishedDelegations<Row = dim_agent_types::FinishedDelegation> {
    pub branch_id: String,
    pub through: u64,
    pub requests: Vec<Row>,
    #[serde(default)]
    pub next: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRead {
    pub branch_id: String,
    pub through: u64,
    pub turn: Option<TurnBoundary>,
    pub output: Option<dim_agent_types::ActiveOutput>,
    #[serde(default)]
    pub input_deleted: bool,
    pub replaced_by: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnBoundary {
    pub turn_id: String,
    pub sequence: u64,
    pub ended: bool,
    #[serde(default)]
    pub outcome: Option<dim_agent_types::TurnOutcome>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDirectory {
    pub branches: Vec<BranchEntry>,
    #[serde(default)]
    pub default_branch_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchEntry {
    #[serde(default)]
    pub title: Option<String>,
    pub purpose: Option<String>,
    pub cut_messages: Option<u64>,
    pub end: Option<dim_agent_types::BranchEndData>,
    pub branch_id: String,
    pub parent_branch_id: Option<String>,
    pub branch_point: Option<u64>,
    pub state: String,
    pub head: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchRename {
    pub session_id: String,
    pub branch_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub branch_id: String,
    #[serde(default)]
    pub parent_branch_id: Option<String>,
    #[serde(default)]
    pub branch_point: Option<u64>,
    #[serde(default)]
    pub create_event: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchTitleNotice {
    pub branch_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalRespond {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub branch_id: Option<String>,
    pub request_id: String,
    pub decision: ApprovalDecision,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResolved {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub decision: ApprovalDecision,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize)]
pub struct MethodTable {
    pub methods: Vec<MethodDeclaration>,
}
#[derive(Deserialize)]
pub struct MethodDeclaration {
    pub name: String,
    pub mutating: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchivedFilter {
    Exclude,
    Include,
    Only,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionArchive {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_inactive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionArchiveResult {
    pub session_id: String,
    pub archived_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionUnarchive {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUnarchiveResult {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionArchiveChanged {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentGet {
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentUpdate {
    pub agent_id: String,
    pub profile: AgentProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDelete {
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub agent_id: String,
    pub default: bool,
    pub name: String,
    pub description: String,
    pub sessions: usize,
    #[serde(default)]
    pub driver: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetail {
    pub agent_id: String,
    pub default: bool,
    pub name: String,
    pub description: String,
    pub sessions: usize,
    #[serde(default)]
    pub driver: Option<Value>,
    pub profile: AgentProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventHubOrigin {
    Tool,
    Client,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubTypeReport {
    pub r#type: String,
    pub description: String,
    pub mode: dim_agent_types::InputMode,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubSourceReport {
    pub source: String,
    pub guide: String,
    pub types: Vec<EventHubTypeReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubSourcesReply {
    pub sources: Vec<EventHubSourceReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventHubSubscriptionsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubTarget {
    pub session_id: String,
    pub branch_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct EventHubLastFailure {
    pub code: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubSubscription {
    pub id: String,
    pub types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "match")]
    pub matches: Option<std::collections::BTreeMap<String, String>>,
    pub target: EventHubTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<dim_agent_types::InputMode>,
    pub origin: EventHubOrigin,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<EventHubLastFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubSubscriptionsReply {
    pub subscriptions: Vec<EventHubSubscription>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventHubSubscribeTarget {
    #[serde(default)]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventHubSubscribeRequest {
    pub types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "match")]
    pub matches: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub target: EventHubSubscribeTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<dim_agent_types::InputMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventHubSubscribeReply {
    pub subscription_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventHubUnsubscribeRequest {
    pub session_id: String,
    pub subscription_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpElicitationAction {
    Accept,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum McpElicitationPrompt {
    Form {
        message: String,
        #[serde(rename = "requestedSchema")]
        requested_schema: serde_json::Value,
    },
    Url {
        message: String,
        url: String,
        #[serde(
            rename = "elicitationId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        elicitation_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationPendingItem {
    pub request_id: String,
    pub server_id: String,
    pub branch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub started_at: u64,
    #[serde(flatten)]
    pub prompt: McpElicitationPrompt,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpElicitationPendingParams {
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "dim_agent_types::optional_non_null"
    )]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationPendingReply {
    pub session_id: String,
    pub requests: Vec<McpElicitationPendingItem>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpElicitationRespondParams {
    pub session_id: String,
    pub request_id: String,
    pub action: McpElicitationAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationRespondReply {
    pub request_id: String,
    pub action: McpElicitationAction,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationRequestedNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub request: McpElicitationPendingItem,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationResolvedNotice {
    pub session_id: String,
    pub request_id: String,
    pub server_id: String,
    pub branch_id: String,
    pub action: McpElicitationAction,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, data: serde_json::Value) -> Event {
        serde_json::from_value(serde_json::json!({
            "id": "e",
            "sequence": 1,
            "create_at": 2,
            "type": "step",
            "name": name,
            "data": data,
        }))
        .expect("a projected tool event")
    }

    #[test]
    fn attach_reply_names_the_active_turn() {
        let attached: Attached = serde_json::from_value(serde_json::json!({
            "turnId": "turn-1",
            "defaultBranch": {"branchId": "b", "sequence": 3},
        }))
        .expect("an attach reply with the active turn");
        assert_eq!(attached.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(attached.default_branch.unwrap().branch_id, "b");
        assert!(
            serde_json::from_value::<Attached>(serde_json::json!({"turnId": 7})).is_err(),
            "a non-string turn id fails the boundary"
        );
        let old: Attached = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(old.turn_id, None);
    }

    #[test]
    fn tool_events_accept_the_projected_identity() {
        let mcp = serde_json::json!({"serverId": "docs", "toolName": "lookup/item"});
        let EventContent::ToolUseStart(start) = event(
            "tool-use-start",
            serde_json::json!({"turn_id":"t","request_id":"r","call_id":"c","name":"mcp_x","mcp":mcp}),
        )
        .content
        else {
            panic!("a tool-use-start")
        };
        assert_eq!(start.mcp.as_ref().unwrap().tool_name, "lookup/item");
        let EventContent::ToolUse(use_event) = event(
            "tool-use",
            serde_json::json!({"turn_id":"t","request_id":"r","call":{"id":"c","name":"mcp_x","input":{},"mcp":mcp}}),
        )
        .content
        else {
            panic!("a tool-use")
        };
        assert_eq!(use_event.call.mcp.unwrap().server_id, "docs");
        let EventContent::ToolCall(batch) = event(
            "tool-call",
            serde_json::json!({"turn_id":"t","request_id":"r","calls":[{"id":"c","name":"mcp_x","input":{},"mcp":mcp}]}),
        )
        .content
        else {
            panic!("a tool-call")
        };
        assert_eq!(batch.calls[0].mcp.as_ref().unwrap().server_id, "docs");
    }

    #[test]
    fn finished_tasks_accept_replies_with_and_without_next() {
        let old_daemon: FinishedTasks = serde_json::from_value(serde_json::json!({
            "branchId": "main",
            "through": 7,
            "tasks": [],
        }))
        .expect("a daemon that predates next");
        assert_eq!(old_daemon.next, None);

        let cursor = serde_json::json!({"binding": "finished exec", "keys": []});
        let paged: FinishedTasks = serde_json::from_value(serde_json::json!({
            "branchId": "main",
            "through": 7,
            "tasks": [],
            "next": cursor,
        }))
        .expect("a current daemon's page");
        assert_eq!(paged.next, Some(cursor));
    }

    #[test]
    fn provider_model_output_event_kinds_decode_as_other() {
        for (name, data) in [
            (
                "provider-tool",
                serde_json::json!({
                    "turn_id": "t",
                    "request_id": "r",
                    "call": {
                        "callId": "s",
                        "name": "deepseek_web_search",
                        "input": {},
                        "output": {"status": "completed"},
                        "isError": false
                    }
                }),
            ),
            (
                "source",
                serde_json::json!({
                    "turn_id": "t",
                    "request_id": "r",
                    "source": {"id": "s", "url": "https://example.test"}
                }),
            ),
        ] {
            assert!(
                matches!(event(name, data).content, EventContent::Other),
                "{name} is an event this client does not render"
            );
        }
    }

    #[test]
    fn a_malformed_identity_fails_the_boundary() {
        for mcp in [
            serde_json::json!({}),
            serde_json::json!({"serverId": "docs"}),
            serde_json::json!("docs"),
        ] {
            assert!(
                serde_json::from_value::<Event>(serde_json::json!({
                    "id": "e",
                    "sequence": 1,
                    "create_at": 2,
                    "type": "step",
                    "name": "tool-use-start",
                    "data": {"turn_id":"t","request_id":"r","call_id":"c","name":"mcp_x","mcp":mcp},
                }))
                .is_err(),
                "{mcp}"
            );
        }
    }

    #[test]
    fn approval_wire_types_round_trip_with_and_without_reason() {
        let without_reason = serde_json::json!({
            "sessionId": "s1",
            "requestId": "req-1",
            "decision": "deny",
        });
        let parsed: ApprovalRespond = serde_json::from_value(without_reason.clone()).unwrap();
        assert_eq!(parsed.branch_id, None);
        assert_eq!(parsed.reason, None);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), without_reason);

        let with_reason = serde_json::json!({
            "sessionId": "s1",
            "branchId": "main",
            "requestId": "req-2",
            "decision": "deny",
            "reason": "use pnpm instead of npm",
        });
        let parsed: ApprovalRespond = serde_json::from_value(with_reason.clone()).unwrap();
        assert_eq!(parsed.branch_id.as_deref(), Some("main"));
        assert_eq!(parsed.reason.as_deref(), Some("use pnpm instead of npm"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), with_reason);

        for invalid in [
            serde_json::json!({
                "sessionId": "s1",
                "requestId": "req-1",
                "decision": "deny",
                "reason": null,
            }),
            serde_json::json!({
                "sessionId": "s1",
                "requestId": "req-1",
                "decision": "deny",
                "extra": true,
            }),
        ] {
            assert!(
                serde_json::from_value::<ApprovalRespond>(invalid.clone()).is_err(),
                "accepted {invalid}"
            );
        }

        let resolved_plain: ApprovalResolved = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "branchId": "main",
            "requestId": "req-1",
            "decision": "allow",
        }))
        .unwrap();
        assert_eq!(resolved_plain.reason, None);

        let resolved_reason: ApprovalResolved = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "branchId": "main",
            "requestId": "req-2",
            "decision": "deny",
            "reason": "do not edit migration files",
        }))
        .unwrap();
        assert_eq!(
            resolved_reason.reason.as_deref(),
            Some("do not edit migration files")
        );
    }

    #[test]
    fn branch_rename_wire_types_round_trip() {
        let request = serde_json::json!({
            "sessionId": "s1",
            "branchId": "b1",
            "title": "Focused review",
        });
        let parsed: BranchRename = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(parsed.session_id, "s1");
        assert_eq!(parsed.branch_id, "b1");
        assert_eq!(parsed.title, "Focused review");
        assert_eq!(serde_json::to_value(&parsed).unwrap(), request);
        assert!(
            serde_json::from_value::<BranchRename>(serde_json::json!({
                "sessionId": "s1",
                "branchId": "b1",
                "title": "Focused review",
                "extra": true,
            }))
            .is_err()
        );

        let info: BranchInfo = serde_json::from_value(serde_json::json!({
            "branchId": "b1",
            "parentBranchId": "main",
            "branchPoint": 2,
            "createEvent": 3,
            "title": "Focused review",
        }))
        .unwrap();
        assert_eq!(info.branch_id, "b1");
        assert_eq!(info.parent_branch_id.as_deref(), Some("main"));
        assert_eq!(info.branch_point, Some(2));
        assert_eq!(info.create_event, Some(3));
        assert_eq!(info.title.as_deref(), Some("Focused review"));

        let notice: BranchTitleNotice = serde_json::from_value(serde_json::json!({
            "branchId": "b1",
            "title": "Focused review",
        }))
        .unwrap();
        assert_eq!(notice.branch_id, "b1");
        assert_eq!(notice.title, "Focused review");
    }

    #[test]
    fn session_archive_wire_types_round_trip() {
        let req = serde_json::json!({
            "sessionId": "s1",
            "requireInactive": true,
        });
        let parsed: SessionArchive = serde_json::from_value(req.clone()).unwrap();
        assert_eq!(parsed.session_id, "s1");
        assert!(parsed.require_inactive);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), req);
        assert!(
            serde_json::from_value::<SessionArchive>(serde_json::json!({
                "sessionId": "s1",
                "extra": true
            }))
            .is_err()
        );

        let reply: SessionArchiveResult = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "archivedAt": 1700000000000u64,
        }))
        .unwrap();
        assert_eq!(reply.archived_at, 1700000000000);

        let unarchive: SessionUnarchive =
            serde_json::from_value(serde_json::json!({"sessionId": "s1"})).unwrap();
        assert_eq!(unarchive.session_id, "s1");

        let archived_notice: SessionArchiveChanged = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "archivedAt": 1700000000000u64,
        }))
        .unwrap();
        assert_eq!(archived_notice.archived_at, Some(1700000000000));

        let unarchived_notice: SessionArchiveChanged =
            serde_json::from_value(serde_json::json!({"sessionId": "s1"})).unwrap();
        assert_eq!(unarchived_notice.archived_at, None);

        for (raw, expected) in [
            ("exclude", ArchivedFilter::Exclude),
            ("include", ArchivedFilter::Include),
            ("only", ArchivedFilter::Only),
        ] {
            let parsed: ArchivedFilter = serde_json::from_value(serde_json::json!(raw)).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(
                serde_json::to_value(parsed).unwrap(),
                serde_json::json!(raw)
            );
        }
    }

    #[test]
    fn agent_crud_wire_types_round_trip() {
        let get_json = serde_json::json!({"agentId": "a1"});
        let get: AgentGet = serde_json::from_value(get_json.clone()).unwrap();
        assert_eq!(get.agent_id, "a1");
        assert_eq!(serde_json::to_value(&get).unwrap(), get_json);
        assert!(
            serde_json::from_value::<AgentGet>(serde_json::json!({"agentId": "a1", "extra": 1}))
                .is_err()
        );

        let profile = AgentProfile {
            name: "Reviewer".into(),
            description: "Reviews code".into(),
            system_prompt: "Check invariants.".into(),
            tools: Some(vec!["read".into()]),
            skills: Some(vec!["docs-style".into()]),
            model: Some(ModelId {
                provider_id: "p1".into(),
                model_id: "m1".into(),
            }),
        };
        let update_json = serde_json::json!({
            "agentId": "a1",
            "profile": {
                "name": "Reviewer",
                "description": "Reviews code",
                "systemPrompt": "Check invariants.",
                "tools": ["read"],
                "skills": ["docs-style"],
                "model": {"providerId": "p1", "modelId": "m1"},
            }
        });
        let update: AgentUpdate = serde_json::from_value(update_json.clone()).unwrap();
        assert_eq!(update.agent_id, "a1");
        assert_eq!(update.profile, profile);
        assert_eq!(serde_json::to_value(&update).unwrap(), update_json);

        let delete_json = serde_json::json!({"agentId": "a1"});
        let delete: AgentDelete = serde_json::from_value(delete_json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&delete).unwrap(), delete_json);

        let detail: AgentDetail = serde_json::from_value(serde_json::json!({
            "agentId": "a1",
            "default": false,
            "name": "Reviewer",
            "description": "Reviews code",
            "sessions": 2,
            "profile": {
                "name": "Reviewer",
                "description": "Reviews code",
                "systemPrompt": "Check invariants.",
                "tools": ["read"],
                "skills": ["docs-style"],
                "model": {"providerId": "p1", "modelId": "m1"},
            }
        }))
        .unwrap();
        assert_eq!(detail.agent_id, "a1");
        assert!(!detail.default);
        assert_eq!(detail.sessions, 2);
        assert_eq!(detail.driver, None);
        assert_eq!(detail.profile, profile);
        let bare = AgentProfile {
            skills: None,
            ..profile.clone()
        };
        assert!(serde_json::to_value(&bare).unwrap().get("skills").is_none());
    }

    #[test]
    fn eventhub_wire_types_round_trip() {
        let sub_req = serde_json::json!({
            "types": ["im.*"],
            "match": {"channel": "general"},
            "target": {"sessionId": "s1", "branchId": "main"},
            "mode": "queue",
        });
        let parsed: EventHubSubscribeRequest = serde_json::from_value(sub_req.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), sub_req);

        let unsub_req = serde_json::json!({
            "sessionId": "s1",
            "subscriptionId": "sub-1",
        });
        let parsed_unsub: EventHubUnsubscribeRequest =
            serde_json::from_value(unsub_req.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed_unsub).unwrap(), unsub_req);
    }

    #[test]
    fn mcp_elicitation_wire_types_round_trip() {
        let respond = serde_json::json!({
            "sessionId": "s1",
            "requestId": "req-1",
            "action": "accept",
            "content": {"confirm": true},
        });
        let parsed: McpElicitationRespondParams = serde_json::from_value(respond.clone()).unwrap();
        assert_eq!(parsed.action, McpElicitationAction::Accept);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), respond);

        let requested: McpElicitationRequestedNotice = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "requestId": "req-1",
            "serverId": "docs",
            "branchId": "main",
            "callId": "call-1",
            "toolName": "deploy",
            "startedAt": 42,
            "mode": "form",
            "message": "Confirm deployment target",
            "requestedSchema": {"type": "object", "properties": {"confirm": {"type": "boolean"}}},
        }))
        .unwrap();
        assert_eq!(requested.request.server_id, "docs");
        assert!(matches!(
            requested.request.prompt,
            McpElicitationPrompt::Form { .. }
        ));

        let url_requested: McpElicitationRequestedNotice =
            serde_json::from_value(serde_json::json!({
                "sessionId": "s1",
                "requestId": "req-2",
                "serverId": "docs",
                "branchId": "main",
                "startedAt": 43,
                "mode": "url",
                "message": "Complete setup in browser",
                "url": "https://example.test/setup",
                "elicitationId": "elicit-1",
            }))
            .unwrap();
        assert!(matches!(
            url_requested.request.prompt,
            McpElicitationPrompt::Url {
                ref url,
                elicitation_id: Some(ref id),
                ..
            } if url == "https://example.test/setup" && id == "elicit-1"
        ));

        let resolved: McpElicitationResolvedNotice = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "requestId": "req-1",
            "serverId": "docs",
            "branchId": "main",
            "action": "cancel",
        }))
        .unwrap();
        assert_eq!(resolved.action, McpElicitationAction::Cancel);
    }
}
