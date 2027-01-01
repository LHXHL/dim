use dim_agent_capabilities::host::session_broadcast::SessionNotice;
use dim_agent_capabilities::model_provider::ModelProgress;
use dim_agent_runtime::{BranchDirectoryEntry, BranchDirectoryState, TimelineInfo};
use dim_agent_types::{AgentEvent, ApprovalDecision, ApprovalSource, EventKind, ModelFailureKind};
use serde::Serialize;
use std::sync::Arc;

use crate::mcp::identity::{self as mcp_identity, ToolIdentities};
use dim_agent_types::{
    ApprovalCallView, ApprovalToolMeta, McpToolIdentity, ToolCall, ToolCallBatchView, ToolCallView,
    ToolDefinition, ToolUseStartView, ToolUseView,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub branch_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_branch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_point: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_event: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}
impl From<TimelineInfo> for BranchInfo {
    fn from(info: TimelineInfo) -> Self {
        Self {
            branch_id: info.id,
            parent_branch_id: info.parent,
            branch_point: info.branch_point,
            create_event: info.create_anchor,
            title: info.title,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDirectoryView {
    #[serde(flatten)]
    pub branch: BranchInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<dim_agent_types::BranchSource>,
    pub state: &'static str,
    pub purpose: Option<String>,
    pub cut_messages: Option<u64>,
    pub end: Option<dim_agent_types::BranchEndData>,
    pub head: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_event: Option<u64>,
}

impl From<BranchDirectoryEntry> for BranchDirectoryView {
    fn from(entry: BranchDirectoryEntry) -> Self {
        Self {
            branch: entry.info.clone().into(),
            source: entry.info.source,
            state: match entry.state {
                BranchDirectoryState::Open => "open",
                BranchDirectoryState::Ending => "ending",
                BranchDirectoryState::Ended => "ended",
            },
            purpose: None,
            cut_messages: None,
            end: None,
            head: entry.head,
            end_event: entry.end_event,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchesResult {
    pub branches: Vec<BranchDirectoryView>,
    pub default_branch_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDefaultResult {
    pub default_branch_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceResult {
    pub branch: BranchInfo,
    pub default_branch_id: String,
    pub event: ProductEvent,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
}

#[derive(Debug)]
pub struct ProductEvent {
    event: Arc<AgentEvent>,
    title: Option<String>,
    version: u32,
    identities: Option<Arc<ToolIdentities>>,
    mcp_identity: bool,
    web_search: bool,
    thread_ref: bool,
    replace: bool,
    replaced_by: Option<String>,
}
const PRODUCT_EVENT_KINDS: &[&str] = &[
    "input/message",
    "input/applied",
    "input/consumed",
    "exec/started",
    "exec/ended",
    "permission/changed",
    "stop/interrupt",
    "turn/start",
    "turn/end",
    "context/configured",
    "context/scope",
    "model/usage",
    "step/model-start",
    "step/thinking",
    "step/text",
    "step/tool-use",
    "step/model-output-end",
    "step/tool-call",
    "step/tool-start",
    "step/tool-completed",
    "branch/create",
    "branch/start",
    "branch/create-failed",
    "collaboration/request",
    "collaboration/cancel",
    "collaboration/close",
    "collaboration/message",
    "collaboration/delivered",
    "collaboration/result",
];
const V3_EVENT_KINDS: &[&str] = &[
    "step/tool-use-start",
    "step/provider-tool",
    "step/source",
    "input/withdraw",
    "input/deleted",
    "context/compact",
    "context/compaction-start",
    "context/compaction",
    "auto-review/decision",
    "branch/end",
    "branch/ended",
    "branch/default",
    "session/forked",
];

impl ProductEvent {
    pub fn new(event: Arc<AgentEvent>, version: u32) -> Option<Self> {
        Self::with_identities(event, version, None, false, false)
    }

    pub fn input_message(
        event: Arc<AgentEvent>,
        version: u32,
        web_search: bool,
        thread_ref: bool,
    ) -> Self {
        Self {
            event,
            title: None,
            version,
            identities: None,
            mcp_identity: false,
            web_search,
            thread_ref,
            replace: false,
            replaced_by: None,
        }
    }

    pub fn with_replacement(mut self, id: Option<String>) -> Self {
        self.replaced_by = id;
        self
    }

    pub fn with_thread_ref(mut self, thread_ref: bool) -> Self {
        self.thread_ref = thread_ref;
        self
    }

    pub fn with_replace_offered(mut self, offered: bool) -> Self {
        self.replace = self.replace && offered;
        self
    }

    pub fn with_identities(
        event: Arc<AgentEvent>,
        version: u32,
        identities: Option<Arc<ToolIdentities>>,
        mcp_identity: bool,
        web_search: bool,
    ) -> Option<Self> {
        if event.parent_call_id.is_some() && version < 4 {
            return None;
        }
        let visible = PRODUCT_EVENT_KINDS.contains(&event.kind.key())
            || (version >= 3 && V3_EVENT_KINDS.contains(&event.kind.key()))
            || matches!(
                &event.kind,
                EventKind::ToolResult(data) if version >= 3 || data.call_event_id.is_some()
            );
        if !visible {
            return None;
        }
        let mut event = event;
        let (title, replace) = match &event.kind {
            EventKind::BranchCreate(data) => (data.title.clone(), data.replace),
            _ => (None, false),
        };
        if title.is_some() || replace {
            let projected = Arc::make_mut(&mut event);
            if let EventKind::BranchCreate(data) = &mut projected.kind {
                data.title = None;
                data.replace = false;
            }
        }
        let title = if version >= 3 { title } else { None };
        Some(Self {
            event,
            title,
            version,
            identities,
            mcp_identity,
            web_search,
            thread_ref: false,
            replace,
            replaced_by: None,
        })
    }

    pub(crate) fn query_filter() -> dim_agent_runtime::QueryFilter {
        use dim_agent_runtime::{QueryFilter, QueryOperand};
        QueryFilter::In {
            value: QueryOperand::Field {
                path: "kind".into(),
            },
            values: PRODUCT_EVENT_KINDS
                .iter()
                .chain(V3_EVENT_KINDS)
                .copied()
                .chain(std::iter::once("step/tool-result"))
                .map(serde_json::Value::from)
                .collect(),
        }
    }
}

impl Serialize for ProductEvent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.event.kind {
            EventKind::ContextConfigured(configured) => {
                let mut view = serde_json::json!({
                    "id": self.event.id, "sequence": self.event.sequence, "create_at": self.event.create_at,
                    "type": "context", "name": "configured",
                    "data": {"timeline": configured.timeline, "revision": configured.revision,
                        "previous": configured.previous, "prompt": configured.prompt,
                        "provider_id": configured.settings.provider_id,
                        "model_id": configured.settings.model_id}
                });
                if self.version >= 3
                    && self.mcp_identity
                    && let Some(tools) = configured.settings.tools.as_deref()
                {
                    view["data"]["tools"] = serde_json::to_value(
                        tools
                            .iter()
                            .map(|tool| ConfiguredToolView::from(tool, self.mcp_identity))
                            .collect::<Vec<_>>(),
                    )
                    .map_err(serde::ser::Error::custom)?;
                }
                if let Some(preferences) = crate::provider::adopted_selection_preferences(
                    configured.settings.config.as_ref(),
                    configured.settings.metadata.as_ref(),
                ) {
                    view["data"]["model_preferences"] =
                        serde_json::to_value(preferences).map_err(serde::ser::Error::custom)?;
                }
                if let Some(provider) = crate::provider::scoped_routes::logical_provider(
                    configured.settings.metadata.as_ref(),
                ) {
                    view["data"]["catalog_provider_id"] = provider.into();
                }
                if let Some(snapshot) = &configured.settings.capability_snapshot {
                    view["data"]["capability_snapshot"] =
                        serde_json::to_value(snapshot).map_err(serde::ser::Error::custom)?;
                }
                if let Some(startup) = configured
                    .settings
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.startup.as_ref())
                {
                    if let Some(window) = startup.auto_compact_window {
                        view["data"]["auto_compact_window"] = window.into();
                    }
                    if startup.auto_compact_window_explicit {
                        view["data"]["auto_compact_window_explicit"] = true.into();
                    }
                }
                view.serialize(serializer)
            }
            EventKind::ToolUseStart(data) if self.version >= 3 => projected(
                &self.event,
                &ToolUseStartView {
                    turn_id: data.turn_id.clone(),
                    request_id: data.request_id.clone(),
                    call_id: data.call_id.clone(),
                    name: data.name.clone(),
                    mcp: mcp_identity::identity(self.identities.as_ref(), &data.name),
                },
                serializer,
            ),
            EventKind::ToolUse(data) if self.version >= 3 => projected(
                &self.event,
                &ToolUseView {
                    turn_id: data.turn_id.clone(),
                    request_id: data.request_id.clone(),
                    call: call_view(&data.call, self.identities.as_ref()),
                },
                serializer,
            ),
            EventKind::ToolCall(data) if self.version >= 3 => projected(
                &self.event,
                &ToolCallBatchView {
                    turn_id: data.turn_id.clone(),
                    request_id: data.request_id.clone(),
                    calls: data
                        .calls
                        .iter()
                        .map(|call| call_view(call, self.identities.as_ref()))
                        .collect(),
                },
                serializer,
            ),
            EventKind::InputMessage(_) => {
                let keep_web_search = self.version >= 3 && self.web_search;
                let keep_thread_ref = self.version >= 3 && self.thread_ref;
                if keep_web_search && keep_thread_ref {
                    return self.event.serialize(serializer);
                }
                let mut value =
                    serde_json::to_value(&self.event).map_err(serde::ser::Error::custom)?;
                if let Some(data) = value
                    .get_mut("data")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    if !keep_web_search {
                        data.remove("web_search");
                    }
                    if !keep_thread_ref {
                        data.remove("references");
                    }
                }
                value.serialize(serializer)
            }
            EventKind::InputWithdraw(_) if !(self.version >= 3 && self.thread_ref) => {
                let mut value =
                    serde_json::to_value(&self.event).map_err(serde::ser::Error::custom)?;
                if let Some(steer) = value
                    .get_mut("data")
                    .and_then(|data| data.get_mut("steer"))
                    .and_then(serde_json::Value::as_object_mut)
                {
                    steer.remove("references");
                }
                value.serialize(serializer)
            }
            EventKind::InputDeleted(_) if self.replaced_by.is_some() => {
                let mut view =
                    serde_json::to_value(&self.event).map_err(serde::ser::Error::custom)?;
                view["replacedBy"] = self.replaced_by.clone().into();
                view.serialize(serializer)
            }
            EventKind::BranchCreate(_) if self.replace => {
                let mut view =
                    serde_json::to_value(&*self.event).map_err(serde::ser::Error::custom)?;
                if let Some(title) = &self.title {
                    view["title"] = title.clone().into();
                }
                view["data"]["replace"] = true.into();
                view.serialize(serializer)
            }
            _ => match &self.title {
                Some(title) => {
                    let mut view =
                        serde_json::to_value(&*self.event).map_err(serde::ser::Error::custom)?;
                    view["title"] = title.clone().into();
                    view.serialize(serializer)
                }
                None => self.event.serialize(serializer),
            },
        }
    }
}

#[derive(Serialize)]
struct ConfiguredToolView<'a> {
    name: &'a str,
    source: dim_agent_types::ToolSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<McpToolIdentity>,
}
impl<'a> ConfiguredToolView<'a> {
    fn from(tool: &'a ToolDefinition, mcp_identity: bool) -> Self {
        Self {
            name: &tool.name,
            source: tool.source,
            mcp: mcp_identity
                .then(|| McpToolIdentity::from_metadata(tool.metadata.as_ref()))
                .flatten(),
        }
    }
}

fn call_view(call: &ToolCall, identities: Option<&Arc<ToolIdentities>>) -> ToolCallView {
    ToolCallView {
        id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        mcp: mcp_identity::identity(identities, &call.name),
    }
}

fn projected<S: serde::Serializer>(
    event: &AgentEvent,
    data: &impl Serialize,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut value = serde_json::to_value(event).map_err(serde::ser::Error::custom)?;
    value["data"] = serde_json::to_value(data).map_err(serde::ser::Error::custom)?;
    value.serialize(serializer)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchState {
    pub branch_id: String,
    pub running: bool,
    pub stopping: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct CreateResult {
    pub branch: BranchInfo,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
}
#[derive(Debug, Serialize)]
pub struct BarrierResult {
    pub sequence: u64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryResult {
    pub events: Vec<Box<serde_json::value::RawValue>>,
    pub through: u64,
    pub next_after: u64,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_start: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayResult {
    pub items: Vec<Box<serde_json::value::RawValue>>,
    pub through: u64,
    pub next_after: u64,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_start: Option<u64>,
}

impl From<HistoryResult> for DisplayResult {
    fn from(page: HistoryResult) -> Self {
        Self {
            items: page.events,
            through: page.through,
            next_after: page.next_after,
            done: page.done,
            next_before: page.next_before,
            turn_start: page.turn_start,
        }
    }
}

#[derive(Debug)]
pub struct CompactionItem {
    pub id: String,
    pub sequence: u64,
    pub create_at: u64,
    pub data: dim_agent_types::CompactionSummary,
}

impl CompactionItem {
    pub fn new(event: &AgentEvent) -> Option<Self> {
        let EventKind::ContextCompaction(data) = &event.kind else {
            return None;
        };
        let dim_agent_types::ContextCompactionResult::Completed {
            strategy,
            diagnostics,
            ..
        } = &data.outcome
        else {
            return None;
        };
        Some(Self {
            id: event.id.clone(),
            sequence: event.sequence,
            create_at: event.create_at,
            data: dim_agent_types::CompactionSummary {
                start: data.start,
                strategy: strategy.clone(),
                missing_sections: diagnostics.strategy.missing_sections(),
                insufficient_space: diagnostics.insufficient_space.clone(),
            },
        })
    }
}

impl Serialize for CompactionItem {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let missing = &self.data.missing_sections;
        let mut item =
            serializer.serialize_struct("CompactionItem", 6 + usize::from(!missing.is_empty()))?;
        if !missing.is_empty() {
            item.serialize_field("missingSections", missing)?;
        }
        item.serialize_field("id", &self.id)?;
        item.serialize_field("sequence", &self.sequence)?;
        item.serialize_field("create_at", &self.create_at)?;
        item.serialize_field("type", "display")?;
        item.serialize_field("name", "compaction")?;
        item.serialize_field("data", &self.data)?;
        item.end()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayNotice {
    pub session_id: String,
    pub branch_id: String,
    pub item: CompactionItem,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeysResult {
    pub through: u64,
    pub entries: Vec<KeyEntry>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    pub key: String,
    pub sequence: u64,
    pub input_id: String,
    pub text: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventNotice {
    pub session_id: String,
    pub branch_id: String,
    pub event: ProductEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_source: Option<dim_agent_types::UsageSource>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub state: BranchState,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub notice: Arc<SessionNotice>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProgressNotice {
    pub session_id: String,
    pub branch_id: String,
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_started_at: Option<u64>,
    pub text: String,
    pub text_offset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_after_sequence: Option<u64>,
    pub thinking: String,
    pub thinking_offset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_delta: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_base_length: Option<u64>,
    pub tools: Vec<ToolProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryProgress>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryProgress {
    pub attempt: u8,
    pub max_attempts: u8,
    pub retry_at_ms: u64,
    pub kind: ModelFailureKind,
    pub reason: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProgress {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpToolIdentity>,
}
impl ModelProgressNotice {
    pub fn new(
        session_id: String,
        branch_id: String,
        progress: ModelProgress,
        identities: Option<&Arc<ToolIdentities>>,
    ) -> Self {
        Self::from_ref(session_id, branch_id, &progress, identities, None)
    }
    pub fn from_ref(
        session_id: String,
        branch_id: String,
        progress: &ModelProgress,
        identities: Option<&Arc<ToolIdentities>>,
        thinking_delta: Option<(u64, String)>,
    ) -> Self {
        let (thinking, thinking_delta, thinking_base_length) = match thinking_delta {
            Some((base_length, delta)) => (String::new(), Some(delta), Some(base_length)),
            None => (progress.thinking.clone(), None, None),
        };
        Self {
            session_id,
            branch_id,
            turn_id: progress.turn_id.clone(),
            request_id: progress.request_id.clone(),
            text_part_id: progress.text_part_id.clone(),
            thinking_part_id: progress.thinking_part_id.clone(),
            thinking_started_at: progress.thinking_started_at,
            text: progress.text.clone(),
            text_offset: progress.text_offset,
            text_after_sequence: progress.text_after_sequence,
            thinking,
            thinking_offset: progress.thinking_offset,
            thinking_delta,
            thinking_base_length,
            tools: progress
                .tools
                .iter()
                .map(|tool| ToolProgress {
                    call_id: tool.call_id.clone(),
                    mcp: mcp_identity::identity(identities, &tool.name),
                    name: tool.name.clone(),
                    arguments: tool.arguments.clone(),
                })
                .collect(),
            retry: progress.retry.as_ref().map(|retry| RetryProgress {
                attempt: retry.attempt,
                max_attempts: retry.max_attempts,
                retry_at_ms: retry.retry_at_ms,
                kind: retry.kind,
                reason: retry.reason.clone(),
            }),
        }
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub source: ApprovalSource,
    pub call: ApprovalCallView,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<ApprovalToolMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<dim_agent_types::grant::SessionGrant>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCancelled {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub reason: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResolved {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub decision: ApprovalDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_types::*;

    #[test]
    fn a_child_batch_parent_is_v4_only() {
        let event = Arc::new(AgentEvent {
            id: "child".into(),
            sequence: 2,
            create_at: 1,
            tags: None,
            parent_call_id: Some("c1".into()),
            kind: EventKind::ToolCall(ToolCallData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                calls: vec![ToolCall {
                    id: "c2".into(),
                    name: "echo".into(),
                    input: Default::default(),
                }],
            }),
        });
        assert!(ProductEvent::new(event.clone(), 2).is_none());
        assert!(ProductEvent::new(event.clone(), 3).is_none());
        let v4 = serde_json::to_value(ProductEvent::new(event, 4).unwrap()).unwrap();
        assert_eq!(v4["parent_call_id"], "c1");
    }

    #[test]
    fn a_v2_branch_create_carries_no_title() {
        let event = Arc::new(AgentEvent {
            id: "create".into(),
            sequence: 9,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::BranchCreate(BranchCreateData {
                replace: false,
                creation_key: None,
                at: BranchCreateAt::Create {},
                source: BranchSource::Host {
                    operation_id: "host".into(),
                },
                branch: "child".into(),
                prompt: "work".into(),
                title: Some("ci watch".into()),
            }),
        });
        let v2 = serde_json::to_value(ProductEvent::new(event, 2).unwrap()).unwrap();
        assert!(
            v2["data"].get("title").is_none(),
            "the frozen v2 event carries no title: {v2}"
        );
        assert!(
            v2.get("title").is_none(),
            "the frozen v2 envelope carries no title: {v2}"
        );
    }

    #[test]
    fn a_v3_branch_create_carries_its_title_in_the_envelope() {
        let titled = Arc::new(AgentEvent {
            id: "create".into(),
            sequence: 9,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::BranchCreate(BranchCreateData {
                replace: false,
                creation_key: None,
                at: BranchCreateAt::Create {},
                source: BranchSource::Host {
                    operation_id: "host".into(),
                },
                branch: "child".into(),
                prompt: "work".into(),
                title: Some("ci watch".into()),
            }),
        });
        for version in [3, 4] {
            let view =
                serde_json::to_value(ProductEvent::new(titled.clone(), version).unwrap()).unwrap();
            assert!(
                view["data"].get("title").is_none(),
                "v{version} keeps the legacy data shape: {view}"
            );
            assert_eq!(view["title"], "ci watch", "v{version}: {view}");
        }

        let mut untitled = (*titled).clone();
        if let EventKind::BranchCreate(data) = &mut untitled.kind {
            data.title = None;
        }
        let untitled = Arc::new(untitled);
        assert_eq!(
            serde_json::to_vec(&ProductEvent::new(untitled.clone(), 3).unwrap()).unwrap(),
            serde_json::to_vec(&*untitled).unwrap(),
            "an untitled event keeps the bytes it had"
        );
    }

    #[test]
    fn a_fork_opening_is_a_v3_fact() {
        let opening = Arc::new(AgentEvent {
            id: "forked".into(),
            sequence: 9,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::SessionForked(SessionForkedData {}),
        });
        assert!(ProductEvent::new(opening.clone(), 3).is_some());
        assert!(ProductEvent::new(opening, 2).is_none());
    }

    fn configured(config: Option<ModelConfig>, metadata: Option<RequestMetadata>) -> ProductEvent {
        ProductEvent::new(
            Arc::new(AgentEvent {
                id: "event".into(),
                sequence: 1,
                create_at: 0,
                tags: None,
                parent_call_id: None,
                kind: EventKind::ContextConfigured(ContextConfiguredData {
                    timeline: "main".into(),
                    revision: "revision".into(),
                    previous: None,
                    prompt: None,
                    settings: Box::new(ModelConfiguration {
                        provider_id: "provider".into(),
                        model_id: "model".into(),
                        capability_snapshot: None,
                        tools: None,
                        tool_sources: Vec::new(),
                        config,
                        metadata,
                    }),
                    system: None,
                    system_source: None,
                }),
            }),
            3,
        )
        .expect("a context/configured event projects")
    }

    fn effort() -> ModelConfig {
        ModelConfig {
            reasoning: Some(ProviderReasoningConfig {
                effort: Some("high".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn protocol(value: serde_json::Value) -> RequestMetadata {
        RequestMetadata {
            extensions: serde_json::Map::from_iter([("providerProtocol".into(), value)]),
            ..Default::default()
        }
    }

    #[test]
    fn a_stored_event_without_a_protocol_projects_no_model_preferences() {
        for event in [
            configured(Some(effort()), None),
            configured(
                Some(effort()),
                Some(protocol(serde_json::json!("no-such-protocol"))),
            ),
            configured(None, Some(protocol(serde_json::json!("openai-chat")))),
        ] {
            let view = serde_json::to_value(&event).unwrap();
            assert!(view["data"].get("model_preferences").is_none(), "{view}");
        }
        let view = serde_json::to_value(configured(
            Some(effort()),
            Some(protocol(serde_json::json!("openai-chat"))),
        ))
        .unwrap();
        assert_eq!(
            view["data"]["model_preferences"],
            serde_json::json!({"reasoningEffort": "high"}),
            "{view}"
        );
    }

    fn identity() -> McpToolIdentity {
        McpToolIdentity::new("github", "read_file").expect("a complete identity")
    }

    fn identities() -> Arc<ToolIdentities> {
        Arc::new(ToolIdentities::from([(
            "mcp_github_abc".into(),
            identity(),
        )]))
    }

    fn tool(
        name: &str,
        server: Option<&str>,
        original: Option<&str>,
    ) -> dim_agent_types::ToolDefinition {
        let mut metadata = serde_json::Map::new();
        if let Some(server) = server {
            metadata.insert("mcpServerId".into(), server.into());
        }
        if let Some(original) = original {
            metadata.insert("mcpOriginalToolName".into(), original.into());
        }
        serde_json::from_value(serde_json::json!({
            "name": name,
            "description": "",
            "inputSchema": {},
            "source": "dynamic",
            "metadata": metadata,
        }))
        .expect("a tool declaration")
    }

    fn event(kind: EventKind) -> Arc<AgentEvent> {
        Arc::new(AgentEvent {
            id: "event".into(),
            sequence: 3,
            create_at: 0,
            tags: None,
            parent_call_id: None,
            kind,
        })
    }

    #[test]
    fn only_a_complete_non_empty_declaration_names_an_identity() {
        assert_eq!(
            serde_json::to_value(identity()).unwrap(),
            serde_json::json!({"serverId": "github", "toolName": "read_file"})
        );
        for (server, original) in [
            (None, None),
            (Some("github"), None),
            (None, Some("read_file")),
            (Some(""), Some("read_file")),
            (Some("github"), Some("")),
        ] {
            assert_eq!(
                McpToolIdentity::from_metadata(
                    tool("mcp_tool", server, original).metadata.as_ref()
                ),
                None,
                "{server:?} {original:?}"
            );
        }
    }

    #[test]
    fn v3_tool_events_project_the_adopted_identity_and_v2_does_not() {
        let start = event(EventKind::ToolUseStart(ToolUseStartData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            call_id: "call".into(),
            name: "mcp_github_abc".into(),
        }));
        let use_event = event(EventKind::ToolUse(ToolUseData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            call: ToolCall {
                id: "call".into(),
                name: "mcp_github_abc".into(),
                input: JsonObject::new(),
            },
        }));
        let batch = event(EventKind::ToolCall(ToolCallData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            calls: vec![ToolCall {
                id: "call".into(),
                name: "mcp_github_abc".into(),
                input: JsonObject::new(),
            }],
        }));
        let expected = serde_json::json!({"serverId": "github", "toolName": "read_file"});
        let projected = |event: Arc<AgentEvent>, version| {
            serde_json::to_value(
                ProductEvent::with_identities(event, version, Some(identities()), true, false)
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(projected(start.clone(), 3)["data"]["mcp"], expected);
        assert_eq!(
            projected(use_event.clone(), 3)["data"]["call"]["mcp"],
            expected
        );
        assert_eq!(
            projected(batch.clone(), 3)["data"]["calls"][0]["mcp"],
            expected
        );
        assert!(
            ProductEvent::with_identities(start, 2, Some(identities()), true, false).is_none(),
            "tool-use-start is a v3 fact"
        );
        for event in [use_event, batch] {
            let v2 = projected(event, 2);
            assert!(
                !serde_json::to_string(&v2).unwrap().contains("\"mcp\""),
                "{v2}"
            );
        }
    }

    #[test]
    fn a_v3_configured_event_lists_lightweight_declarations() {
        let mut event = configured(None, None);
        let none = serde_json::to_value(&event).unwrap();
        assert!(none["data"].get("tools").is_none(), "{none}");
        Arc::get_mut(&mut event.event).expect("a sole event").kind =
            EventKind::ContextConfigured(ContextConfiguredData {
                timeline: "main".into(),
                revision: "revision".into(),
                previous: None,
                prompt: None,
                settings: Box::new(ModelConfiguration {
                    provider_id: "provider".into(),
                    model_id: "model".into(),
                    capability_snapshot: None,
                    tools: Some(vec![tool(
                        "mcp_github_abc",
                        Some("github"),
                        Some("read_file"),
                    )]),
                    tool_sources: Vec::new(),
                    config: None,
                    metadata: None,
                }),
                system: None,
                system_source: None,
            });
        let declared = ProductEvent::with_identities(event.event.clone(), 3, None, true, false)
            .expect("a context/configured event projects");
        let view = serde_json::to_value(&declared).unwrap();
        assert_eq!(
            view["data"]["tools"],
            serde_json::json!([{
                "name": "mcp_github_abc",
                "source": "dynamic",
                "mcp": {"serverId": "github", "toolName": "read_file"}
            }]),
            "{view}"
        );
        assert!(view["data"]["tools"][0].get("inputSchema").is_none());
        assert!(view["data"]["tools"][0].get("description").is_none());

        let undeclared = serde_json::to_value(&event).unwrap();
        assert_eq!(
            undeclared["data"],
            serde_json::json!({
                "timeline": "main", "revision": "revision", "previous": null,
                "prompt": null, "provider_id": "provider", "model_id": "model"
            }),
            "an undeclared v3 reader keeps the pre-declaration configured shape: {undeclared}"
        );
        assert!(
            !serde_json::to_string(&undeclared)
                .unwrap()
                .contains("\"mcp\""),
            "{undeclared}"
        );

        event.version = 2;
        let view = serde_json::to_value(&event).unwrap();
        assert!(view["data"].get("tools").is_none(), "{view}");
    }

    #[test]
    fn web_search_projects_only_to_declaring_v3_connections() {
        use dim_agent_types::{ProviderToolData, ProviderToolOutput, SourceData, SourceReference};
        let input_event = event(EventKind::InputMessage(dim_agent_types::InputMessageData {
            web_search: Some(true),
            ..dim_agent_types::InputMessageData::text("q", None)
        }));
        let view = |version, web_search| {
            serde_json::to_value(
                ProductEvent::with_identities(
                    input_event.clone(),
                    version,
                    None,
                    false,
                    web_search,
                )
                .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(view(4, true)["data"]["web_search"], true);
        assert!(
            view(4, false)["data"]
                .as_object()
                .unwrap()
                .get("web_search")
                .is_none()
        );
        assert_eq!(view(3, true)["data"]["web_search"], true);
        assert!(
            view(2, true)["data"]
                .as_object()
                .unwrap()
                .get("web_search")
                .is_none(),
            "v2 never receives the member"
        );

        let tool = event(EventKind::ProviderTool(ProviderToolData {
            turn_id: "t".into(),
            request_id: "r".into(),
            call: ProviderToolOutput {
                call_id: "s".into(),
                name: "deepseek_web_search".into(),
                input: Default::default(),
                output: Default::default(),
                is_error: false,
            },
        }));
        assert!(ProductEvent::new(tool.clone(), 2).is_none());
        assert!(ProductEvent::new(tool, 3).is_some());
        let source = event(EventKind::Source(SourceData {
            turn_id: "t".into(),
            request_id: "r".into(),
            source: SourceReference {
                id: "s".into(),
                url: "https://example.test".into(),
                title: None,
                provider_metadata: None,
            },
        }));
        assert!(ProductEvent::new(source.clone(), 2).is_none());
        assert!(ProductEvent::new(source, 3).is_some());
    }

    #[test]
    fn thread_references_project_only_to_declaring_v3_and_v4_connections() {
        let reference = dim_agent_types::InputReference::Session {
            session_id: "target".into(),
        };
        let input_event = event(EventKind::InputMessage(dim_agent_types::InputMessageData {
            references: vec![reference.clone()],
            ..dim_agent_types::InputMessageData::text("q", None)
        }));
        let view = |ev: &Arc<AgentEvent>, version, thread_ref| {
            serde_json::to_value(
                ProductEvent::with_identities(ev.clone(), version, None, false, false)
                    .unwrap()
                    .with_thread_ref(thread_ref),
            )
            .unwrap()
        };
        for version in [3u32, 4] {
            assert_eq!(
                view(&input_event, version, true)["data"]["references"],
                serde_json::json!([{"kind": "session", "sessionId": "target"}])
            );
            assert!(
                view(&input_event, version, false)["data"]
                    .as_object()
                    .unwrap()
                    .get("references")
                    .is_none()
            );
        }
        assert!(
            view(&input_event, 2, true)["data"]
                .as_object()
                .unwrap()
                .get("references")
                .is_none()
        );

        let withdraw_event = event(EventKind::InputWithdraw(
            dim_agent_types::InputWithdrawData {
                input_id: "i1".into(),
                reason: None,
                steer: Some(dim_agent_types::InputMessageData {
                    references: vec![reference],
                    ..dim_agent_types::InputMessageData::text("steer", None)
                }),
            },
        ));
        for version in [3u32, 4] {
            assert_eq!(
                view(&withdraw_event, version, true)["data"]["steer"]["references"],
                serde_json::json!([{"kind": "session", "sessionId": "target"}])
            );
            assert!(
                view(&withdraw_event, version, false)["data"]["steer"]
                    .as_object()
                    .unwrap()
                    .get("references")
                    .is_none()
            );
        }
        assert!(
            ProductEvent::with_identities(withdraw_event, 2, None, false, false).is_none(),
            "v2 does not project input/withdraw"
        );
    }

    #[test]
    fn web_search_and_thread_references_project_independently_on_the_same_input() {
        let reference = dim_agent_types::InputReference::Session {
            session_id: "target".into(),
        };
        let input_event = event(EventKind::InputMessage(dim_agent_types::InputMessageData {
            web_search: Some(true),
            references: vec![reference],
            ..dim_agent_types::InputMessageData::text("both", None)
        }));
        let view = |version, web_search, thread_ref| {
            serde_json::to_value(
                ProductEvent::with_identities(
                    input_event.clone(),
                    version,
                    None,
                    false,
                    web_search,
                )
                .unwrap()
                .with_thread_ref(thread_ref),
            )
            .unwrap()
        };
        for version in [3u32, 4] {
            for (web_search, thread_ref) in
                [(true, true), (true, false), (false, true), (false, false)]
            {
                let projected = view(version, web_search, thread_ref);
                assert_eq!(
                    projected["data"].get("web_search") == Some(&serde_json::json!(true)),
                    web_search,
                    "v{version} web_search={web_search} thread_ref={thread_ref}: {projected}"
                );
                assert_eq!(
                    projected["data"].get("references")
                        == Some(&serde_json::json!([{"kind": "session", "sessionId": "target"}])),
                    thread_ref,
                    "v{version} web_search={web_search} thread_ref={thread_ref}: {projected}"
                );
            }
        }
        let v2 = view(2, true, true);
        assert!(v2["data"].get("web_search").is_none(), "{v2}");
        assert!(v2["data"].get("references").is_none(), "{v2}");
    }

    #[test]
    fn progress_tools_carry_the_identity() {
        let mut map = ToolIdentities::new();
        map.insert("mcp_github_abc".into(), identity());
        let notice = ModelProgressNotice::new(
            "session".into(),
            "main".into(),
            ModelProgress {
                tools: vec![dim_agent_capabilities::model_provider::ToolProgress {
                    call_id: "call".into(),
                    name: "mcp_github_abc".into(),
                    arguments: "{".into(),
                }],
                ..Default::default()
            },
            Some(&Arc::new(map)),
        );
        let view = serde_json::to_value(notice).unwrap();
        assert_eq!(
            view["tools"][0]["mcp"],
            serde_json::json!({"serverId": "github", "toolName": "read_file"}),
            "{view}"
        );
    }
}
