//! Product events and display items; positions are branch sequences.
use dim_agent_capabilities::session_broadcast::SessionNotice;
use dim_agent_runtime::{BranchDirectoryEntry, BranchDirectoryState, ModelProgress, TimelineInfo};
use dim_agent_types::{AgentEvent, ApprovalDecision, BranchSource, EventKind, ModelFailureKind};
use serde::Serialize;
use std::sync::Arc;

use crate::mcp_identity::{self, ToolIdentities};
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
    /// The line's short name; absent for the root. The reply is v3 and later,
    /// and `session.branch_create` clears it for a frozen v2 connection.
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

/// One branch directory record; `session.branch.get` also reads its display fields.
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
    /// The line's `branch/end` sequence; absent while open.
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

/// `session.branches`: every line of the Session, and the one its conversation
/// is on. `defaultBranchId` is top level rather than a flag on a row, because a
/// row cannot express zero or two defaults (design §14).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchesResult {
    pub branches: Vec<BranchDirectoryView>,
    pub default_branch_id: String,
}

/// `session.branch_set_default`: the line the Session's conversation is on now.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDefaultResult {
    pub default_branch_id: String,
}

#[derive(Debug)]
pub struct ProductEvent {
    event: Arc<AgentEvent>,
    /// The line's title a v3 or later envelope carries; `None` for every other
    /// event and for a v2 connection, whose encoding is frozen.
    title: Option<String>,
    version: u32,
    identities: Option<Arc<ToolIdentities>>,
    mcp_identity: bool,
    /// The connection declared `session.submit.webSearch`: `input/message`
    /// then carries `web_search`.
    web_search: bool,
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
    "branch/end",
    "branch/ended",
    "branch/default",
    "session/forked",
];

impl ProductEvent {
    /// `version` is the connection's protocol version (2, 3 or 4).
    pub fn new(event: Arc<AgentEvent>, version: u32) -> Option<Self> {
        Self::with_identities(event, version, None, false, false)
    }

    /// The receipt of one written input, for the connection that wrote it.
    /// `input/message` is always part of the product set, so no version check
    /// can drop it.
    pub fn input_message(event: Arc<AgentEvent>, version: u32, web_search: bool) -> Self {
        Self {
            event,
            title: None,
            version,
            identities: None,
            mcp_identity: false,
            web_search,
        }
    }

    /// [`Self::new`] with the adopted tool identities this event's projection
    /// may name. `v2` and earlier never carry them. `web_search` is the
    /// connection's declaration of `session.submit.webSearch`.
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
        // The `data` shape of `branch/create` predates the line's title, and
        // the v3 and v4 clients this event reaches decode it with a type that
        // refuses unknown fields. Those versions carry the title in the
        // envelope instead; v2 keeps its frozen shape and carries none.
        let title = match &event.kind {
            EventKind::BranchCreate(data) => data.title.clone(),
            _ => None,
        };
        if title.is_some() {
            let projected = Arc::make_mut(&mut event);
            if let EventKind::BranchCreate(data) = &mut projected.kind {
                data.title = None;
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
        })
    }

    /// The visible facts of protocol v3 history; earlier protocols reject that method.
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
                // The adopted startup compaction choice (#2235 PR 1b): clients
                // resolve the session's effective window without re-deriving
                // the startup exemption, on history the same as on the replies.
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
            EventKind::InputMessage(_) if self.version >= 3 && self.web_search => {
                self.event.serialize(serializer)
            }
            EventKind::InputMessage(_) => {
                let mut value =
                    serde_json::to_value(&self.event).map_err(serde::ser::Error::custom)?;
                if let Some(data) = value
                    .get_mut("data")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    data.remove("web_search");
                }
                value.serialize(serializer)
            }
            _ => match &self.title {
                // `title` is an additive envelope member: a client that does not
                // know it ignores it, and an untitled event keeps the encoding it
                // had.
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

/// The lightweight declaration `context/configured` projects beside its
/// model fields; the model request's own schemas stay off the wire.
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
    /// The active turn's identity, on protocol v3 and later; absent while no
    /// started turn is running or stopping.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct CreateResult {
    pub branch: BranchInfo,
    /// Work the submit checks did not do, for the caller to show (Hooks
    /// A.6.2). Only this reply carries them: a branch's first input is its
    /// prompt, so no check's warning enters it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<dim_agent_types::SubmitWarning>,
}
#[derive(Debug, Serialize)]
pub struct BarrierResult {
    pub sequence: u64,
}
/// `session.history`: a page of the branch's own facts. Each event is the
/// encoded form the reply carries, so the byte budget in
/// `connection::tree` counts the bytes the transport writes.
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
                insufficient_space: diagnostics.insufficient_space.clone(),
            },
        })
    }
}

impl Serialize for CompactionItem {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut item = serializer.serialize_struct("CompactionItem", 6)?;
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

/// `session.keys`: the live keyed blocks of one branch segment at `through`,
/// ascending by the carrying input's sequence and by block order inside one
/// input (keyed-blocks §2.2).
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
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub state: BranchState,
}
/// v3 `session.notice`: an owner's Session notice with its fields unchanged.
/// No sequence and no replay (design: appserver/session-notices.md).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedNotice {
    pub session_id: String,
    #[serde(flatten)]
    pub notice: Arc<SessionNotice>,
}
/// The branch's model output not yet written to the Timeline (ADR agent-029).
/// Display state: no sequence, never persisted, each notice replaces the last.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProgressNotice {
    pub session_id: String,
    pub branch_id: String,
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    /// Stable identity of the open text block, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_part_id: Option<String>,
    /// Stable identity of the open thinking block, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_part_id: Option<String>,
    /// Unix milliseconds at which the open thinking block started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_started_at: Option<u64>,
    pub text: String,
    /// Unicode scalar values of this request's `step/text` deltas before `text`.
    pub text_offset: u64,
    pub thinking: String,
    /// Unicode scalar values of this request's `step/thinking` deltas before `thinking`.
    pub thinking_offset: u64,
    pub tools: Vec<ToolProgress>,
    /// The retry this request is waiting to make, while it sleeps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryProgress>,
}
/// A retry a request is waiting for, shown while it sleeps.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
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
        Self {
            session_id,
            branch_id,
            turn_id: progress.turn_id,
            request_id: progress.request_id,
            text_part_id: progress.text_part_id,
            thinking_part_id: progress.thinking_part_id,
            thinking_started_at: progress.thinking_started_at,
            text: progress.text,
            text_offset: progress.text_offset,
            thinking: progress.thinking,
            thinking_offset: progress.thinking_offset,
            tools: progress
                .tools
                .into_iter()
                .map(|tool| ToolProgress {
                    call_id: tool.call_id,
                    mcp: mcp_identity::identity(identities, &tool.name),
                    name: tool.name,
                    arguments: tool.arguments,
                })
                .collect(),
            retry: progress.retry.map(|retry| RetryProgress {
                attempt: retry.attempt,
                max_attempts: retry.max_attempts,
                retry_at_ms: retry.retry_at_ms,
                kind: retry.kind,
                reason: retry.reason,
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
    pub source: BranchSource,
    pub call: ApprovalCallView,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<ApprovalToolMeta>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCancelled {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub reason: String,
}
/// A committed `approval/respond`, including losing responses answered `Unknown`.
/// A notice after `approval.cancelled` for the same `requestId` is a losing
/// response, even if it is the first resolved notice. Clients retire the question
/// on its first terminal notice; this notice does not confirm acceptance or start.
/// An `approval.cancelled` after an accepted allow means the call did not start.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResolved {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub decision: ApprovalDecision,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_types::*;

    /// A child batch reaches only v4; older clients keep their old projection.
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

    /// The v1 and v2 event encodings are frozen: a v2 connection reads the
    /// `branch/create` shape that predates the line's title.
    #[test]
    fn a_v2_branch_create_carries_no_title() {
        let event = Arc::new(AgentEvent {
            id: "create".into(),
            sequence: 9,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::BranchCreate(BranchCreateData {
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

    /// A v3 or v4 connection reads the legacy event data and finds the title in
    /// the envelope; an untitled event keeps the encoding it had.
    #[test]
    fn a_v3_branch_create_carries_its_title_in_the_envelope() {
        let titled = Arc::new(AgentEvent {
            id: "create".into(),
            sequence: 9,
            create_at: 1,
            tags: None,
            parent_call_id: None,
            kind: EventKind::BranchCreate(BranchCreateData {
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
    fn progress_tools_carry_the_identity() {
        let mut map = ToolIdentities::new();
        map.insert("mcp_github_abc".into(), identity());
        let notice = ModelProgressNotice::new(
            "session".into(),
            "main".into(),
            ModelProgress {
                tools: vec![dim_agent_runtime::ToolProgress {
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
