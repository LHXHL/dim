use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::panic::AssertUnwindSafe;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use dim_agent_capabilities::agent_loop::external_agent::{
    ExecutionContext, ExternalAgentError, ExternalHistoryMessage, ExternalHistoryPart,
    ExternalHistoryRole, SessionCloseReply, SessionCloseRequest,
    TurnOutcome as ExternalTurnOutcome, TurnRunReply, TurnRunRequest, normalize_utf8_path,
};
use dim_agent_capabilities::agent_loop::{AgentLoop, StopSubmissionAction, external_agent_loop};
use dim_agent_capabilities::environment::SessionEnvironments;
use dim_agent_capabilities::history::HistoryRenderer;
use dim_agent_capabilities::host_config::HostAdoption;
use dim_agent_capabilities::model_provider::{
    ModelProgress, ModelProvider, external_model_provider,
};
use dim_agent_capabilities::permission::PermissionState;
use dim_agent_capabilities::permission::approval::Approval;
use dim_agent_capabilities::prompt::state::PromptSnapshot;
use dim_agent_capabilities::prompt::{Prompt, TurnDelivery};
use dim_agent_capabilities::workspace_tools::tool_binding::ToolBinding;
use dim_agent_questions::Questions;
use dim_agent_runtime::{
    AgentError, BranchLifecycle, BranchPhase, CAPABILITY_RELOADING, Dispatcher, LoopPhase,
    LoopSnapshot, Names, QueryComparison, QueryFilter, QueryOperand, QueryOutput, QueryPage,
    QuerySelect, QuerySpec, SESSION_GROUP, SessionConfig, SessionLifecycle, SessionPhase,
    SessionScope, StateCell, Timeline, TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, ContentBlock, EventDraft, EventKind, ExtensionEvent, FinishReason,
    InputAppliedData, InputConsumedData, InputDeletedData, InputMessageData, InputMode, Message,
    MessageContent, MessagePart, ModelOutputEndData, ModelOutputOutcome, ModelStartData, Role,
    TimelinePosition, ToolCallResult, ToolResult, ToolResultData, TurnEndData, TurnOutcome,
    TurnStartData, UserInput,
};
use futures_util::FutureExt;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis_bridge::session::{Value as SessionValue, decode_value, settle};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::sink::{ActiveTurn, ExternalTurnRegistry};
use super::{
    CURSOR_EXTENSION_DOMAIN, CURSOR_EXTENSION_NAME, EXTERNAL_DRIVER_BINDING_KEY,
    EXTERNAL_PROXY_BRANCH_PART, ExternalDriverBinding, call_dispatch,
};

const TURN_RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BranchExternalCursor {
    dim_session_id: String,
    dim_branch_id: String,
    external_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume_token: Option<String>,
}

struct Applied {
    id: String,
    sequence: u64,
    mode: InputMode,
}

impl Applied {
    fn new(event: &AgentEvent, data: &InputAppliedData) -> Self {
        Self {
            id: data.input_id.clone(),
            sequence: event.sequence,
            mode: data.mode.unwrap_or_default(),
        }
    }
}

enum TurnSlot {
    Loading,
    Idle,
    Running(RunningTurn),
}

impl TurnSlot {
    fn running(&self) -> Option<&RunningTurn> {
        match self {
            Self::Running(turn) => Some(turn),
            Self::Loading | Self::Idle => None,
        }
    }
}

struct RunningTurn {
    turn_id: String,
    opener: String,
    cancel: CancellationToken,
    interrupted: Option<String>,
    ending: bool,
}

#[derive(Default)]
struct CursorState {
    external_session_id: Option<String>,
    resume_token: Option<String>,
    persisted: bool,
    used: bool,
}

struct RunnerState {
    session_id: String,
    branch_id: String,
    driver_id: String,
    generation: u64,
    prior_history: bool,
    session_config: SessionConfig,
    branch_lifecycle: Arc<BranchLifecycle>,
    session_scope: Arc<SessionScope>,
    timeline: Arc<Timeline>,
    dispatcher: Arc<Dispatcher>,
    tool_binding: Arc<ToolBinding>,
    prompt: Arc<Prompt>,
    approval: Arc<Approval>,
    questions: Option<Arc<Questions>>,
    permission_state: Option<Arc<StateCell<PermissionState>>>,
    prompt_snapshot: Option<Arc<StateCell<PromptSnapshot>>>,
    environments: Option<Arc<SessionEnvironments>>,
    registry: Arc<ExternalTurnRegistry>,
    loop_cell: Arc<StateCell<LoopSnapshot>>,
    progress_cell: Arc<StateCell<ModelProgress>>,
    lifecycle: CancellationToken,
    tasks: TaskTracker,
    closed: AtomicBool,
    ending: AtomicBool,
    interrupted_at: AtomicU64,
    turn: Mutex<TurnSlot>,
    pending: Mutex<Vec<Applied>>,
    claimed: Mutex<HashSet<String>>,
    messages: Mutex<HashMap<String, InputMessageData>>,
    cursor: Mutex<CursorState>,
}

impl RunnerState {
    fn stop_turn(&self, turn_id: &str, reason: String) -> dim_agent_runtime::Result<Option<u64>> {
        let mut slot = self.turn.lock().unwrap();
        let TurnSlot::Running(turn) = &mut *slot else {
            return Ok(None);
        };
        if turn.turn_id != turn_id
            || turn.ending
            || turn.interrupted.is_some()
            || turn.cancel.is_cancelled()
        {
            return Ok(None);
        }
        let Some(sequence) = dim_agent_runtime::core::try_interrupt_turn(&self.timeline, &reason)?
        else {
            return Ok(None);
        };
        turn.interrupted = Some(reason);
        Ok(Some(sequence))
    }

    fn stop_submission(
        &self,
        line: &dim_agent_runtime::Line,
        input_id: &str,
        reason: String,
    ) -> dim_agent_runtime::Result<Option<StopSubmissionAction>> {
        let mut slot = self.turn.lock().unwrap();
        if let TurnSlot::Running(turn) = &mut *slot
            && turn.opener == input_id
        {
            if turn.ending || turn.interrupted.is_some() || turn.cancel.is_cancelled() {
                return Ok(None);
            }
            let Some(sequence) =
                dim_agent_runtime::core::try_interrupt_turn(&self.timeline, &reason)?
            else {
                return Ok(None);
            };
            turn.interrupted = Some(reason);
            return Ok(Some(StopSubmissionAction::Turn {
                turn_id: turn.turn_id.clone(),
                interrupt: sequence,
            }));
        }
        if self.ending.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let interrupted_at = self.interrupted_at.load(Ordering::Acquire);
        let mut claimed = self.claimed.lock().unwrap();
        let mut pending = self.pending.lock().unwrap();
        let Some(index) = pending.iter().position(|input| {
            input.mode != InputMode::Append
                && input.sequence > interrupted_at
                && !claimed.contains(&input.id)
        }) else {
            return Ok(None);
        };
        if pending[index].id != input_id {
            return Ok(None);
        }
        let Some(sequence) = line.append_if_active(EventKind::InputDeleted(InputDeletedData {
            input_id: input_id.to_owned(),
        }))?
        else {
            return Ok(None);
        };
        claimed.insert(input_id.to_owned());
        pending.remove(index);
        Ok(Some(StopSubmissionAction::Deleted { sequence }))
    }

    fn publish_loop(&self, slot: &TurnSlot) {
        let phase = match slot {
            TurnSlot::Running(turn) if turn.interrupted.is_some() => LoopPhase::Stopping,
            TurnSlot::Running(_) => LoopPhase::Running,
            TurnSlot::Loading if self.first_driving_input().is_some() => LoopPhase::Running,
            TurnSlot::Idle | TurnSlot::Loading => LoopPhase::Idle,
        };
        let snapshot = LoopSnapshot {
            phase,
            turn_id: slot.running().map(|turn| turn.turn_id.clone()),
        };
        if self.loop_cell.get() != snapshot {
            self.loop_cell.set(snapshot);
        }
    }

    fn first_driving_input(&self) -> Option<String> {
        if self.ending.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return None;
        }
        let interrupted_at = self.interrupted_at.load(Ordering::Acquire);
        let claimed = self.claimed.lock().unwrap();
        self.pending
            .lock()
            .unwrap()
            .iter()
            .find(|input| {
                input.mode != InputMode::Append
                    && input.sequence > interrupted_at
                    && !claimed.contains(&input.id)
            })
            .map(|input| input.id.clone())
    }

    async fn rebuild(self: &Arc<Self>) -> dim_agent_runtime::Result<u64> {
        loop {
            let through = self.timeline.committed();
            match self.rebuild_at(through).await {
                Err(AgentError::Cancelled(_))
                    if self.timeline.committed() != through && !self.lifecycle.is_cancelled() => {}
                result => return result.map(|()| through),
            }
        }
    }

    async fn rebuild_at(self: &Arc<Self>, through: u64) -> dim_agent_runtime::Result<()> {
        let mut cursor = CursorState::default();
        let mut pending: Vec<Applied> = Vec::new();
        let mut claimed: HashSet<String> = HashSet::new();
        let mut messages: HashMap<String, InputMessageData> = HashMap::new();
        let mut open_turn: Option<String> = None;
        let mut open_request: Option<String> = None;
        let mut last_request: Option<String> = None;
        let mut open_tools: Vec<String> = Vec::new();
        let mut ending = false;
        let mut interrupted_at = 0u64;

        let mut after = None;
        loop {
            let reply = self
                .timeline
                .query(TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: None,
                    through: Some(through),
                    include_publishing: true,
                    query: QuerySpec {
                        filter: Some(QueryFilter::In {
                            value: QueryOperand::Field {
                                path: "kind".into(),
                            },
                            values: vec![
                                "input/message".into(),
                                "input/applied".into(),
                                "input/consumed".into(),
                                "input/deleted".into(),
                                "branch/end".into(),
                                "stop/interrupt".into(),
                                "turn/start".into(),
                                "turn/end".into(),
                                "step/model-start".into(),
                                "step/model-output-end".into(),
                                "step/tool-use-start".into(),
                                "step/tool-result".into(),
                                format!("{CURSOR_EXTENSION_DOMAIN}/{CURSOR_EXTENSION_NAME}").into(),
                            ],
                        }),
                        select: QuerySelect::Events,
                        group_by: Vec::new(),
                        pick: None,
                        order_by: Vec::new(),
                    },
                    page: Some(QueryPage {
                        limit: NonZeroU64::new(256).expect("non-zero page size"),
                        after,
                    }),
                })
                .await?;
            let QueryOutput::Events { events } = reply.result else {
                unreachable!("event selection returns events");
            };
            for row in events {
                let event = row.event;
                match &event.kind {
                    EventKind::InputMessage(data) => {
                        messages.insert(event.id.clone(), data.clone());
                    }
                    EventKind::InputApplied(data) => {
                        if !claimed.contains(&data.input_id) {
                            pending.push(Applied::new(&event, data));
                        }
                    }
                    EventKind::InputConsumed(data) => {
                        claimed.insert(data.input_id.clone());
                        pending.retain(|item| item.id != data.input_id);
                    }
                    EventKind::InputDeleted(data) => {
                        claimed.insert(data.input_id.clone());
                        pending.retain(|item| item.id != data.input_id);
                    }
                    EventKind::BranchEnd(_) => {
                        ending = true;
                    }
                    EventKind::StopInterrupt(_) => {
                        interrupted_at = interrupted_at.max(event.sequence);
                    }
                    EventKind::TurnStart(data) => {
                        open_turn = Some(data.turn_id.clone());
                        open_request = None;
                        last_request = None;
                        open_tools.clear();
                    }
                    EventKind::ModelStart(data) => {
                        if open_turn.as_deref() == Some(data.turn_id.as_str()) {
                            open_request = Some(data.request_id.clone());
                            last_request = Some(data.request_id.clone());
                        }
                    }
                    EventKind::ModelOutputEnd(data) => {
                        if open_request.as_deref() == Some(data.request_id.as_str()) {
                            open_request = None;
                        }
                    }
                    EventKind::ToolUseStart(data) => {
                        if open_turn.as_deref() == Some(data.turn_id.as_str()) {
                            open_tools.push(data.call_id.clone());
                        }
                    }
                    EventKind::ToolResult(data) => {
                        if open_turn.as_deref() == Some(data.turn_id.as_str()) {
                            for item in &data.results {
                                open_tools.retain(|id| id != &item.call_id);
                            }
                        }
                    }
                    EventKind::TurnEnd(data) => {
                        if open_turn.as_deref() == Some(data.turn_id.as_str()) {
                            open_turn = None;
                            open_request = None;
                            last_request = None;
                            open_tools.clear();
                        }
                    }
                    EventKind::Extension(ext)
                        if ext.domain() == CURSOR_EXTENSION_DOMAIN
                            && ext.name() == CURSOR_EXTENSION_NAME =>
                    {
                        if let Ok(stored) =
                            serde_json::from_value::<BranchExternalCursor>(ext.data().clone())
                            && stored.dim_session_id == self.session_id
                            && stored.dim_branch_id == self.branch_id
                        {
                            cursor.external_session_id = Some(stored.external_session_id);
                            cursor.resume_token = stored.resume_token;
                            cursor.persisted = true;
                        }
                    }
                    _ => {}
                }
            }
            if reply.next.is_none() {
                break;
            }
            after = reply.next;
        }

        self.ending.store(ending, Ordering::Release);
        self.interrupted_at.store(interrupted_at, Ordering::Release);
        *self.pending.lock().unwrap() = pending;
        *self.claimed.lock().unwrap() = claimed;
        *self.messages.lock().unwrap() = messages;
        *self.cursor.lock().unwrap() = cursor;
        self.publish_loop(&self.turn.lock().unwrap());

        if let Some(turn_id) = open_turn {
            let mut drafts = Vec::new();
            if let Some(request_id) = open_request {
                drafts.push(EventDraft::from(EventKind::ModelOutputEnd(
                    ModelOutputEndData {
                        turn_id: turn_id.clone(),
                        request_id,
                        outcome: ModelOutputOutcome::Failed {
                            error: CAPABILITY_RELOADING.into(),
                            budget: None,
                            presentation: None,
                            failure: None,
                        },
                    },
                )));
            }
            if !open_tools.is_empty() {
                let request_id = last_request.unwrap_or_else(|| turn_id.clone());
                let results = open_tools
                    .into_iter()
                    .map(|call_id| ToolCallResult {
                        call_id,
                        result: ToolResult::error(CAPABILITY_RELOADING),
                    })
                    .collect();
                drafts.push(EventDraft::from(EventKind::ToolResult(ToolResultData {
                    turn_id: turn_id.clone(),
                    request_id,
                    call_event_id: None,
                    results,
                })));
            }
            drafts.push(EventDraft::from(EventKind::TurnEnd(TurnEndData {
                turn_id,
                outcome: TurnOutcome::Failed {
                    error: CAPABILITY_RELOADING.into(),
                },
            })));
            self.timeline.append_batch(drafts)?;
            return Ok(());
        }
        self.maybe_start_turn(Some(through))
    }

    fn on_event(self: &Arc<Self>, event: Arc<AgentEvent>) -> dim_agent_runtime::Result<()> {
        match &event.kind {
            EventKind::InputMessage(data) => {
                self.messages
                    .lock()
                    .unwrap()
                    .insert(event.id.clone(), data.clone());
                Ok(())
            }
            EventKind::InputApplied(data) => {
                {
                    let claimed = self.claimed.lock().unwrap();
                    if !claimed.contains(&data.input_id) {
                        self.pending
                            .lock()
                            .unwrap()
                            .push(Applied::new(&event, data));
                    }
                }
                self.maybe_start_turn(None)
            }
            EventKind::InputConsumed(data) => {
                self.claimed.lock().unwrap().insert(data.input_id.clone());
                self.pending
                    .lock()
                    .unwrap()
                    .retain(|item| item.id != data.input_id);
                Ok(())
            }
            EventKind::InputDeleted(data) => {
                self.claimed.lock().unwrap().insert(data.input_id.clone());
                self.pending
                    .lock()
                    .unwrap()
                    .retain(|item| item.id != data.input_id);
                Ok(())
            }
            EventKind::StopInterrupt(data) => {
                self.interrupted_at
                    .fetch_max(event.sequence, Ordering::AcqRel);
                let mut slot = self.turn.lock().unwrap();
                if let TurnSlot::Running(turn) = &mut *slot {
                    if turn.interrupted.is_none() {
                        turn.interrupted = Some(data.reason.clone());
                    }
                    let cancel = turn.cancel.clone();
                    self.publish_loop(&slot);
                    drop(slot);
                    cancel.cancel();
                }
                Ok(())
            }
            EventKind::BranchEnd(_) => {
                self.ending.store(true, Ordering::Release);
                let mut slot = self.turn.lock().unwrap();
                if let TurnSlot::Running(turn) = &mut *slot {
                    if turn.interrupted.is_none() {
                        turn.interrupted = Some("Branch ended".into());
                    }
                    let cancel = turn.cancel.clone();
                    self.publish_loop(&slot);
                    drop(slot);
                    cancel.cancel();
                }
                Ok(())
            }
            EventKind::TurnStart(_) => Ok(()),
            EventKind::TurnEnd(data) => {
                let mut slot = self.turn.lock().unwrap();
                if slot
                    .running()
                    .is_some_and(|turn| turn.turn_id == data.turn_id)
                {
                    *slot = TurnSlot::Idle;
                    self.publish_loop(&slot);
                }
                drop(slot);
                self.maybe_start_turn(None)
            }
            EventKind::Extension(ext)
                if ext.domain() == CURSOR_EXTENSION_DOMAIN
                    && ext.name() == CURSOR_EXTENSION_NAME =>
            {
                if let Ok(stored) =
                    serde_json::from_value::<BranchExternalCursor>(ext.data().clone())
                    && stored.dim_session_id == self.session_id
                    && stored.dim_branch_id == self.branch_id
                {
                    let mut cursor = self.cursor.lock().unwrap();
                    cursor.external_session_id = Some(stored.external_session_id);
                    cursor.resume_token = stored.resume_token;
                    cursor.persisted = true;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn activate(
        self: &Arc<Self>,
        session: &SessionLifecycle,
    ) -> dim_agent_runtime::Result<()> {
        if !self.branch_lifecycle.activated().await || !session.activated().await {
            return Ok(());
        }
        loop {
            let through = self.timeline.committed();
            self.dispatcher
                .reached(through)
                .await
                .map_err(AgentError::from)?;
            let mut slot = self.turn.lock().unwrap();
            *slot = TurnSlot::Idle;
            match self.start_turn(&mut slot, Some(through)) {
                Err(AgentError::Cancelled(_)) if self.timeline.committed() != through => {
                    *slot = TurnSlot::Loading;
                }
                result => {
                    self.publish_loop(&slot);
                    return result;
                }
            }
        }
    }

    fn maybe_start_turn(
        self: &Arc<Self>,
        rebuilt_through: Option<u64>,
    ) -> dim_agent_runtime::Result<()> {
        let mut slot = self.turn.lock().unwrap();
        if matches!(*slot, TurnSlot::Loading) {
            self.publish_loop(&slot);
            return Ok(());
        }
        self.start_turn(&mut slot, rebuilt_through)
    }

    fn start_turn(
        self: &Arc<Self>,
        slot: &mut TurnSlot,
        rebuilt_through: Option<u64>,
    ) -> dim_agent_runtime::Result<()> {
        if slot.running().is_some()
            || self.branch_lifecycle.phase() != BranchPhase::Active
            || self.session_scope.phase() != SessionPhase::Active
            || self.branch_lifecycle.is_ended()
            || self.lifecycle.is_cancelled()
        {
            return Ok(());
        }
        let Some(opener) = self.first_driving_input() else {
            return Ok(());
        };
        let mut claimed = self.claimed.lock().unwrap();
        let mut pending = self.pending.lock().unwrap();
        let input_ids: Vec<_> = pending
            .iter()
            .map(|input| input.id.clone())
            .filter(|id| claimed.insert(id.clone()))
            .collect();
        let turn_id = uuid::Uuid::new_v4().to_string();
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut drafts = Vec::with_capacity(input_ids.len() + 2);
        drafts.push(EventDraft::from(EventKind::TurnStart(TurnStartData {
            turn_id: turn_id.clone(),
        })));
        for input_id in &input_ids {
            drafts.push(EventDraft::from(EventKind::InputConsumed(
                InputConsumedData {
                    input_id: input_id.clone(),
                },
            )));
        }
        drafts.push(EventDraft::from(EventKind::ModelStart(ModelStartData {
            turn_id: turn_id.clone(),
            request_id: request_id.clone(),
        })));
        let started =
            self.tool_binding
                .start_turn(&self.prompt, &turn_id, || match rebuilt_through {
                    Some(through) => self.timeline.append_at(through, drafts)?.ok_or_else(|| {
                        AgentError::Cancelled("timeline moved during external turn recovery".into())
                    }),
                    None => self.timeline.append_batch(drafts),
                });
        let (appended, host_config) = started.inspect_err(|_| {
            for id in &input_ids {
                claimed.remove(id);
            }
        })?;
        pending.clear();
        drop(pending);
        drop(claimed);
        let turn_start_seq = appended[0].sequence;
        let cancel = self.lifecycle.child_token();
        *slot = TurnSlot::Running(RunningTurn {
            turn_id: turn_id.clone(),
            opener,
            cancel: cancel.clone(),
            interrupted: None,
            ending: false,
        });
        self.publish_loop(slot);

        let runner = self.clone();
        self.tasks.spawn(async move {
            let outcome = AssertUnwindSafe(runner.execute_turn(
                turn_id.clone(),
                request_id.clone(),
                turn_start_seq,
                input_ids,
                host_config,
                cancel,
            ))
            .catch_unwind()
            .await;
            if let Err(panic) = outcome {
                let message = dim_agent_runtime::panic_message(panic);
                let active = runner.registry.get(&turn_id);
                if let Some(active) = active {
                    active.close_admission();
                    active.cancel.cancel();
                    active.wait_callbacks_drained().await;
                    runner.registry.unregister(&turn_id);
                    runner.progress_cell.set(ModelProgress::default());
                    let drafts = active.take_settlement_drafts(
                        ModelOutputOutcome::Failed {
                            error: message.clone(),
                            budget: None,
                            presentation: None,
                            failure: None,
                        },
                        TurnOutcome::Failed {
                            error: message.clone(),
                        },
                        &message,
                    );
                    let _ = runner.settle_turn_drafts(drafts);
                } else {
                    runner.registry.unregister(&turn_id);
                    runner.progress_cell.set(ModelProgress::default());
                    let _ = runner.settle_turn_raw(
                        &turn_id,
                        &request_id,
                        ModelOutputOutcome::Failed {
                            error: message.clone(),
                            budget: None,
                            presentation: None,
                            failure: None,
                        },
                        TurnOutcome::Failed { error: message },
                    );
                }
            }
        });
        Ok(())
    }

    async fn collect_user_input(
        &self,
        input_ids: &[String],
        handover_inputs: Vec<InputMessageData>,
    ) -> UserInput {
        let mut content = Vec::new();
        for input_id in input_ids {
            let cached = self.messages.lock().unwrap().get(input_id).cloned();
            let data = match cached {
                Some(data) => Some(data),
                None => self.lookup_input_message(input_id).await,
            };
            if let Some(data) = data {
                append_input_content(&mut content, data);
            }
        }
        for data in handover_inputs {
            append_input_content(&mut content, data);
        }
        UserInput { content }
    }

    async fn collect_handover_inputs(
        &self,
        after_seq: u64,
        turn_id: &str,
        request_id: &str,
    ) -> dim_agent_runtime::Result<Vec<InputMessageData>> {
        let through = self.timeline.committed();
        let from = after_seq.saturating_add(1);
        if from > through {
            return Ok(Vec::new());
        }
        let mut inputs = Vec::new();
        let mut after = None;
        loop {
            let reply = self
                .timeline
                .query(TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    from: Some(TimelinePosition {
                        branch_id: self.branch_id.clone(),
                        sequence: from,
                    }),
                    through: Some(through),
                    include_publishing: true,
                    query: QuerySpec {
                        filter: Some(QueryFilter::Compare {
                            left: QueryOperand::Field {
                                path: "kind".into(),
                            },
                            comparison: QueryComparison::Eq,
                            right: QueryOperand::Value {
                                value: "input/message".into(),
                            },
                        }),
                        select: QuerySelect::Events,
                        group_by: Vec::new(),
                        pick: None,
                        order_by: Vec::new(),
                    },
                    page: Some(QueryPage {
                        limit: NonZeroU64::new(256).expect("non-zero page size"),
                        after,
                    }),
                })
                .await?;
            let QueryOutput::Events { events } = reply.result else {
                unreachable!("event selection returns events");
            };
            for row in events {
                if let EventKind::InputMessage(data) = &row.event.kind
                    && data.handover.as_ref().is_some_and(|handover| {
                        handover.turn_id == turn_id && handover.request_id == request_id
                    })
                {
                    inputs.push(data.clone());
                }
            }
            if reply.next.is_none() {
                break;
            }
            after = reply.next;
        }
        Ok(inputs)
    }

    fn settle_turn_setup_error(
        &self,
        turn_id: &str,
        request_id: &str,
        cancel: &CancellationToken,
        error: AgentError,
    ) {
        if cancel.is_cancelled() || matches!(error, AgentError::Cancelled(_)) {
            let interrupted_reason = self
                .turn
                .lock()
                .unwrap()
                .running()
                .filter(|turn| turn.turn_id == turn_id)
                .and_then(|turn| turn.interrupted.clone());
            let reason = interrupted_reason.unwrap_or_else(|| {
                if self.closed.load(Ordering::Acquire) {
                    CAPABILITY_RELOADING.into()
                } else {
                    "Interrupted by user".into()
                }
            });
            let _ = self.settle_turn_raw(
                turn_id,
                request_id,
                ModelOutputOutcome::Cancelled {
                    reason: reason.clone(),
                },
                TurnOutcome::Cancelled { reason },
            );
        } else {
            let message = error.to_string();
            let _ = self.settle_turn_raw(
                turn_id,
                request_id,
                ModelOutputOutcome::Failed {
                    error: message.clone(),
                    budget: None,
                    presentation: None,
                    failure: None,
                },
                TurnOutcome::Failed { error: message },
            );
        }
    }

    async fn lookup_input_message(&self, input_id: &str) -> Option<InputMessageData> {
        let reply = self
            .timeline
            .query(TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: None,
                through: Some(self.timeline.committed()),
                include_publishing: true,
                query: QuerySpec {
                    filter: Some(QueryFilter::Compare {
                        left: QueryOperand::Field { path: "id".into() },
                        comparison: QueryComparison::Eq,
                        right: QueryOperand::Value {
                            value: input_id.into(),
                        },
                    }),
                    select: QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::MIN,
                    after: None,
                }),
            })
            .await
            .ok()?;
        let QueryOutput::Events { events } = reply.result else {
            return None;
        };
        events.into_iter().find_map(|row| match &row.event.kind {
            EventKind::InputMessage(data) => Some(data.clone()),
            _ => None,
        })
    }

    async fn project_prior_history(
        &self,
        through: u64,
    ) -> dim_agent_runtime::Result<Vec<ExternalHistoryMessage>> {
        if through == 0 && self.timeline.ancestors().is_empty() {
            return Ok(Vec::new());
        }
        let (_, entries) = HistoryRenderer::default()
            .rendered_context(&self.timeline, through)
            .await?;
        Ok(entries
            .iter()
            .filter_map(|entry| project_history_message(&entry.message))
            .collect())
    }

    fn current_model_and_reasoning(&self) -> (Option<String>, Option<String>) {
        let prompt_cfg = self
            .prompt_snapshot
            .as_ref()
            .and_then(|cell| cell.get().configuration);
        let (model_id, model_config) = match prompt_cfg {
            Some(cfg) => (cfg.model_id, cfg.config),
            None => (
                self.session_config.model.model_id.clone(),
                self.session_config.model.config.clone(),
            ),
        };
        let model_id = (!model_id.trim().is_empty()).then_some(model_id);
        let reasoning_effort = model_config.as_ref().and_then(|cfg| {
            cfg.reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.effort.clone())
                .or_else(|| {
                    cfg.provider_options.as_ref().and_then(|options| {
                        options
                            .openai
                            .as_ref()
                            .and_then(|o| o.reasoning_effort.clone())
                            .or_else(|| {
                                options
                                    .openai_compatible
                                    .as_ref()
                                    .and_then(|o| o.reasoning_effort.clone())
                            })
                    })
                })
        });
        (model_id, reasoning_effort)
    }

    fn current_execution_context(&self) -> Result<ExecutionContext, ExternalAgentError> {
        let (env, raw_cwd) = if let Some(environments) = &self.environments {
            let state = environments.get();
            if dim_agent_capabilities::environment::managed_parent(environments).is_some() {
                let resolved =
                    state
                        .resolve(None)
                        .map_err(|error| ExternalAgentError::Unavailable {
                            message: error.to_string(),
                        })?;
                (resolved.target.as_str().to_owned(), resolved.cwd)
            } else {
                let default_env = state.default_env;
                let cwd = state
                    .envs
                    .get(&default_env)
                    .map(|entry| entry.cwd.clone())
                    .unwrap_or_else(|| self.session_config.cwd.clone());
                (default_env, cwd)
            }
        } else if let Some(config) = &self.session_config.environments {
            let default_env = config.default_env.clone();
            let cwd = config
                .envs
                .get(&default_env)
                .map(|entry| entry.cwd.clone())
                .unwrap_or_else(|| self.session_config.cwd.clone());
            (default_env, cwd)
        } else {
            ("local".to_owned(), self.session_config.cwd.clone())
        };
        let cwd = normalize_utf8_path(&raw_cwd)?;
        let execution = ExecutionContext {
            env,
            cwd,
            additional_roots: Vec::new(),
        };
        execution.validate()?;
        Ok(execution)
    }

    async fn execute_turn(
        &self,
        turn_id: String,
        request_id: String,
        turn_start_seq: u64,
        input_ids: Vec<String>,
        host_config: Option<HostAdoption>,
        cancel: CancellationToken,
    ) {
        let ready = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                Err(AgentError::Cancelled("turn cancelled before startup".into()))
            }
            result = self.dispatcher.reached(turn_start_seq) => result.map_err(AgentError::from),
        };
        if let Err(error) = ready {
            self.settle_turn_setup_error(&turn_id, &request_id, &cancel, error);
            return;
        }
        let handover_inputs = if let Some(snapshot) = host_config {
            let delivery = TurnDelivery {
                turn_id: turn_id.clone(),
                request_id: request_id.clone(),
            };
            if let Err(error) = self
                .tool_binding
                .adopt_host(&self.prompt, &self.timeline, snapshot, delivery, &cancel)
                .await
            {
                self.settle_turn_setup_error(&turn_id, &request_id, &cancel, error);
                return;
            }
            match self
                .collect_handover_inputs(turn_start_seq, &turn_id, &request_id)
                .await
            {
                Ok(inputs) => inputs,
                Err(error) => {
                    self.settle_turn_setup_error(&turn_id, &request_id, &cancel, error);
                    return;
                }
            }
        } else {
            Vec::new()
        };
        let input = self.collect_user_input(&input_ids, handover_inputs).await;
        let (external_session_id, resume_token, was_used) = {
            let mut cursor = self.cursor.lock().unwrap();
            let was_used = cursor.used;
            let session_id = cursor
                .external_session_id
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone();
            cursor.used = true;
            (session_id, cursor.resume_token.clone(), was_used)
        };
        let prior_history = if self.prior_history && !was_used && resume_token.is_none() {
            match self
                .project_prior_history(turn_start_seq.saturating_sub(1))
                .await
            {
                Ok(history) => history,
                Err(error) => {
                    let message = format!("failed to project prior history: {error}");
                    let _ = self.settle_turn_raw(
                        &turn_id,
                        &request_id,
                        ModelOutputOutcome::Failed {
                            error: message.clone(),
                            budget: None,
                            presentation: None,
                            failure: None,
                        },
                        TurnOutcome::Failed { error: message },
                    );
                    return;
                }
            }
        } else {
            Vec::new()
        };
        let (model_id, reasoning_effort) = self.current_model_and_reasoning();
        let permission_preset = self
            .permission_state
            .as_ref()
            .map(|cell| cell.get().policy.preset)
            .unwrap_or(self.session_config.permission_policy.preset);
        let execution = match self.current_execution_context() {
            Ok(execution) => execution,
            Err(error) => {
                let message = error.to_string();
                let _ = self.settle_turn_raw(
                    &turn_id,
                    &request_id,
                    ModelOutputOutcome::Failed {
                        error: message.clone(),
                        budget: None,
                        presentation: None,
                        failure: None,
                    },
                    TurnOutcome::Failed { error: message },
                );
                return;
            }
        };
        let driver_failed = Arc::new(Mutex::new(None::<String>));
        let driver_failed_notify = Arc::new(Notify::new());
        let active = Arc::new(ActiveTurn::new(
            self.generation,
            turn_id.clone(),
            request_id.clone(),
            self.branch_id.clone(),
            self.timeline.clone(),
            self.approval.clone(),
            self.environments.clone(),
            execution.env.clone(),
            self.questions.clone(),
            self.progress_cell.clone(),
            cancel.clone(),
            driver_failed.clone(),
            driver_failed_notify.clone(),
        ));
        self.registry.register(active.clone());

        let request = TurnRunRequest {
            session_id: external_session_id.clone(),
            turn_id: turn_id.clone(),
            input,
            model_id,
            reasoning_effort,
            permission_preset,
            execution,
            resume_token: resume_token.clone(),
            prior_history,
            ephemeral_mcp_servers: Vec::new(),
        };

        let result = self
            .invoke_turn_run(&request, &cancel, &driver_failed, &driver_failed_notify)
            .await;
        active.close_admission();
        cancel.cancel();
        active.wait_callbacks_drained().await;
        self.registry.unregister(&turn_id);
        self.progress_cell.set(ModelProgress::default());

        let failed_reason = driver_failed.lock().unwrap().clone();
        let interrupted_reason = self
            .turn
            .lock()
            .unwrap()
            .running()
            .filter(|turn| turn.turn_id == turn_id)
            .and_then(|turn| turn.interrupted.clone());

        match result {
            TurnCallResult::Replied(reply) => {
                let next_token = reply.resume_token.clone();
                let should_persist = {
                    let mut cursor = self.cursor.lock().unwrap();
                    let changed = !cursor.persisted || cursor.resume_token != next_token;
                    cursor.resume_token = next_token;
                    let token_to_save = cursor.resume_token.clone();
                    if changed {
                        cursor.persisted = true;
                        Some(token_to_save)
                    } else {
                        None
                    }
                };
                if let Some(token_to_save) = should_persist {
                    self.persist_cursor(&external_session_id, token_to_save);
                }
                match reply.outcome {
                    ExternalTurnOutcome::Completed => {
                        let drafts = active.take_settlement_drafts(
                            ModelOutputOutcome::Completed {
                                finish_reason: FinishReason::EndTurn,
                            },
                            TurnOutcome::Completed {
                                reason: "end_turn".into(),
                            },
                            "Tool call ended without result",
                        );
                        let _ = self.settle_turn_drafts(drafts);
                    }
                    ExternalTurnOutcome::Cancelled => {
                        let reason = interrupted_reason.unwrap_or_else(|| "Turn cancelled".into());
                        let drafts = active.take_settlement_drafts(
                            ModelOutputOutcome::Cancelled {
                                reason: reason.clone(),
                            },
                            TurnOutcome::Cancelled {
                                reason: reason.clone(),
                            },
                            &reason,
                        );
                        let _ = self.settle_turn_drafts(drafts);
                    }
                }
            }
            TurnCallResult::Cancelled => {
                if let Some(error) = failed_reason {
                    let drafts = active.take_settlement_drafts(
                        ModelOutputOutcome::Failed {
                            error: error.clone(),
                            budget: None,
                            presentation: None,
                            failure: None,
                        },
                        TurnOutcome::Failed {
                            error: error.clone(),
                        },
                        &error,
                    );
                    let _ = self.settle_turn_drafts(drafts);
                } else {
                    let reason = interrupted_reason.unwrap_or_else(|| {
                        if self.closed.load(Ordering::Acquire) {
                            CAPABILITY_RELOADING.into()
                        } else {
                            "Interrupted by user".into()
                        }
                    });
                    let drafts = active.take_settlement_drafts(
                        ModelOutputOutcome::Cancelled {
                            reason: reason.clone(),
                        },
                        TurnOutcome::Cancelled {
                            reason: reason.clone(),
                        },
                        &reason,
                    );
                    let _ = self.settle_turn_drafts(drafts);
                }
            }
            TurnCallResult::DriverFailed => {
                let message = failed_reason.unwrap_or_else(|| {
                    format!("External agent driver `{}` disconnected", self.driver_id)
                });
                let drafts = active.take_settlement_drafts(
                    ModelOutputOutcome::Failed {
                        error: message.clone(),
                        budget: None,
                        presentation: None,
                        failure: None,
                    },
                    TurnOutcome::Failed {
                        error: message.clone(),
                    },
                    &message,
                );
                let _ = self.settle_turn_drafts(drafts);
            }
            TurnCallResult::Failed(error) => {
                let message = failed_reason.unwrap_or(error);
                let drafts = active.take_settlement_drafts(
                    ModelOutputOutcome::Failed {
                        error: message.clone(),
                        budget: None,
                        presentation: None,
                        failure: None,
                    },
                    TurnOutcome::Failed {
                        error: message.clone(),
                    },
                    &message,
                );
                let _ = self.settle_turn_drafts(drafts);
            }
        }
    }

    async fn invoke_turn_run(
        &self,
        request: &TurnRunRequest,
        cancel: &CancellationToken,
        driver_failed: &Mutex<Option<String>>,
        driver_failed_notify: &Notify,
    ) -> TurnCallResult {
        if driver_failed.lock().unwrap().is_some() {
            return TurnCallResult::DriverFailed;
        }
        if cancel.is_cancelled() {
            return TurnCallResult::Cancelled;
        }
        let Some(dispatch) = self.registry.dispatch_for_generation(self.generation) else {
            return TurnCallResult::Failed(format!(
                "External agent driver `{}` is unavailable",
                self.driver_id
            ));
        };
        let encoded = match serde_json::to_value(request) {
            Ok(value) => value,
            Err(error) => return TurnCallResult::Failed(error.to_string()),
        };
        let cancel_signal = cancel.clone();
        let cancelled_arg = SessionValue::callback(move |_| {
            let signal = cancel_signal.clone();
            Ok(SessionValue::future(async move {
                signal.cancelled().await;
                Ok(SessionValue::Undefined)
            }))
        });
        let reply = match dispatch.invoke(
            "turnRun",
            SessionValue::List(vec![encoded.into(), cancelled_arg]),
        ) {
            Ok(reply) => reply,
            Err(error) => {
                return TurnCallResult::Failed(ExternalAgentError::from_bridge(&error).to_string());
            }
        };

        let failed_notified = driver_failed_notify.notified();
        tokio::pin!(failed_notified);
        failed_notified.as_mut().enable();
        if driver_failed.lock().unwrap().is_some() {
            return TurnCallResult::DriverFailed;
        }

        let settled = settle(reply);
        tokio::pin!(settled);
        let turn_deadline = tokio::time::sleep(TURN_RUN_TIMEOUT);
        tokio::pin!(turn_deadline);

        enum WaitBranch {
            Settled(Result<SessionValue, rutis_bridge::session::Error>),
            Cancelled,
            TimedOut,
            DriverFailed,
        }

        let branch = tokio::select! {
            biased;
            _ = &mut failed_notified => WaitBranch::DriverFailed,
            result = &mut settled => WaitBranch::Settled(result),
            _ = cancel.cancelled() => WaitBranch::Cancelled,
            _ = &mut turn_deadline => WaitBranch::TimedOut,
        };

        match branch {
            WaitBranch::DriverFailed => TurnCallResult::DriverFailed,
            WaitBranch::Settled(result) => decode_turn_result(result, false),
            WaitBranch::Cancelled => {
                let cleanup = tokio::select! {
                    biased;
                    _ = &mut failed_notified => return TurnCallResult::DriverFailed,
                    result = &mut settled => result,
                };
                decode_turn_result(cleanup, true)
            }
            WaitBranch::TimedOut => {
                cancel.cancel();
                let _ = tokio::select! {
                    biased;
                    _ = &mut failed_notified => return TurnCallResult::DriverFailed,
                    result = &mut settled => result,
                };
                TurnCallResult::Failed(format!(
                    "External agent turn timed out after {}s",
                    TURN_RUN_TIMEOUT.as_secs()
                ))
            }
        }
    }

    fn persist_cursor(&self, external_session_id: &str, resume_token: Option<String>) {
        let payload = BranchExternalCursor {
            dim_session_id: self.session_id.clone(),
            dim_branch_id: self.branch_id.clone(),
            external_session_id: external_session_id.to_owned(),
            resume_token,
        };
        if let Ok(value) = serde_json::to_value(payload)
            && let Ok(ext) =
                ExtensionEvent::new(CURSOR_EXTENSION_DOMAIN, CURSOR_EXTENSION_NAME, value)
        {
            let _ = self
                .timeline
                .append(EventDraft::from(EventKind::Extension(ext)));
        }
    }

    fn settle_turn_raw(
        &self,
        turn_id: &str,
        request_id: &str,
        model_outcome: ModelOutputOutcome,
        turn_outcome: TurnOutcome,
    ) -> dim_agent_runtime::Result<()> {
        self.settle_turn_drafts((
            vec![
                EventKind::ModelOutputEnd(ModelOutputEndData {
                    turn_id: turn_id.to_owned(),
                    request_id: request_id.to_owned(),
                    outcome: model_outcome,
                })
                .into(),
            ],
            TurnEndData {
                turn_id: turn_id.to_owned(),
                outcome: turn_outcome,
            },
        ))
    }

    fn settle_turn_drafts(
        &self,
        (drafts, end): (Vec<EventDraft>, TurnEndData),
    ) -> dim_agent_runtime::Result<()> {
        let result = {
            let mut slot = self.turn.lock().unwrap();
            let TurnSlot::Running(turn) = &mut *slot else {
                return Ok(());
            };
            if turn.turn_id != end.turn_id || turn.ending {
                return Ok(());
            }
            turn.ending = true;
            dim_agent_runtime::core::append_turn_end(
                &self.timeline,
                drafts,
                end,
                turn.interrupted.as_deref(),
            )
        };
        if let Err(error) = result {
            if !matches!(
                error,
                AgentError::Closed(_) | AgentError::Cancelled(_) | AgentError::BranchEnded(_)
            ) {
                self.dispatcher.fail(error.clone().into());
            }
            return Err(error);
        }
        Ok(())
    }

    async fn close_external_session(&self) -> rutis::Result<()> {
        let session_id = {
            let cursor = self.cursor.lock().unwrap();
            cursor
                .used
                .then(|| cursor.external_session_id.clone())
                .flatten()
        };
        let Some(session_id) = session_id else {
            return Ok(());
        };
        let Some((dispatch, retired)) = self.registry.driver_handle_for_generation(self.generation)
        else {
            return Ok(());
        };
        let service_name = format!("externalAgent@{}", self.driver_id);
        let close_call = call_dispatch::<SessionCloseReply>(
            dispatch,
            &service_name,
            "sessionClose",
            (SessionCloseRequest { session_id },),
        );
        tokio::select! {
            biased;
            result = close_call => result.map(|_| ()).map_err(|error| {
                rutis::Error::from(ErrorKind::PluginFailed(
                    format!(
                        "external agent `{}` sessionClose failed: {error}",
                        self.driver_id
                    )
                    .into(),
                ))
            }),
            _ = retired.cancelled() => Err(rutis::Error::from(ErrorKind::PluginFailed(
                format!(
                    "external agent `{}` disconnected before acknowledging sessionClose",
                    self.driver_id
                )
                .into(),
            ))),
        }
    }
}

fn append_input_content(content: &mut Vec<ContentBlock>, data: InputMessageData) {
    if let Some(user) = data.user {
        content.extend(user.content);
    } else {
        for block in data.blocks {
            let dim_agent_types::InputBlock::Raw { text, .. } = block;
            if !text.is_empty() {
                content.push(ContentBlock::Text { text });
            }
        }
    }
}

fn decode_turn_result(
    result: Result<SessionValue, rutis_bridge::session::Error>,
    cancelled: bool,
) -> TurnCallResult {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            let ext_err = ExternalAgentError::from_bridge(&error);
            if cancelled && matches!(ext_err, ExternalAgentError::TurnInactive { .. }) {
                return TurnCallResult::Cancelled;
            }
            return TurnCallResult::Failed(ext_err.to_string());
        }
    };
    match decode_value::<TurnRunReply>(value) {
        Ok(reply) => TurnCallResult::Replied(reply),
        Err(error) => TurnCallResult::Failed(format!("invalid turnRun reply: {error}")),
    }
}

fn project_history_message(message: &Message) -> Option<ExternalHistoryMessage> {
    let role = match message.role {
        Role::User => ExternalHistoryRole::User,
        Role::Assistant => ExternalHistoryRole::Assistant,
        Role::ToolResult => ExternalHistoryRole::ToolResult,
    };
    let parts = match &message.content {
        MessageContent::Text(text) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![ExternalHistoryPart::Text { text: text.clone() }]
            }
        }
        MessageContent::Parts(raw_parts) => raw_parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => {
                    Some(ExternalHistoryPart::Text { text: text.clone() })
                }
                MessagePart::Image { source } => Some(ExternalHistoryPart::Image {
                    source: source.clone(),
                }),
                MessagePart::ToolUse {
                    id, name, input, ..
                } => Some(ExternalHistoryPart::ToolUse {
                    call_id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                }),
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } => Some(ExternalHistoryPart::ToolResult {
                    call_id: tool_use_id.clone(),
                    content: content.clone(),
                    is_error: *is_error,
                }),
                MessagePart::Thinking { .. } => None,
            })
            .collect(),
    };
    (!parts.is_empty()).then_some(ExternalHistoryMessage { role, parts })
}

enum TurnCallResult {
    Replied(TurnRunReply),
    Cancelled,
    DriverFailed,
    Failed(String),
}

pub(crate) struct ExternalProxyBranchPlugin {
    agent_loop: Key<AgentLoop>,
    model_provider: Key<ModelProvider>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    tool_binding: Key<ToolBinding>,
    prompt: Key<Prompt>,
    branch_lifecycle: Key<BranchLifecycle>,
    session_scope: Key<SessionScope>,
    session_lifecycle: Key<SessionLifecycle>,
    approval: Key<Approval>,
    registry: Key<ExternalTurnRegistry>,
    binding: Key<ExternalDriverBinding>,
    permission_state: Key<StateCell<PermissionState>>,
    prompt_snapshot: Key<StateCell<PromptSnapshot>>,
    environments: Option<Key<SessionEnvironments>>,
    questions: Option<Key<Questions>>,
}

impl ExternalProxyBranchPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        let session_instance = names.instance(SESSION_GROUP)?;
        Ok(Self {
            agent_loop: names.key()?,
            model_provider: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            tool_binding: names.key()?,
            prompt: names.key()?,
            branch_lifecycle: names.key()?,
            session_scope: names.key()?,
            session_lifecycle: names.key()?,
            approval: names.key()?,
            registry: names.key()?,
            binding: Key::named(EXTERNAL_DRIVER_BINDING_KEY).instance(session_instance),
            permission_state: names.state_cell()?,
            prompt_snapshot: names.state_cell()?,
            environments: names
                .registered::<SessionEnvironments>()
                .then(|| names.key())
                .transpose()?,
            questions: names
                .registered::<Questions>()
                .then(|| names.key())
                .transpose()?,
        })
    }
}

impl DynPlugin for ExternalProxyBranchPlugin {
    fn name(&self) -> &str {
        EXTERNAL_PROXY_BRANCH_PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.tool_binding.erase(),
            self.prompt.erase(),
            self.branch_lifecycle.erase(),
            self.session_scope.erase(),
            self.session_lifecycle.erase(),
            self.approval.erase(),
            self.registry.erase(),
            self.binding.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let tool_binding = ctx.require_at(&self.tool_binding)?;
            let prompt = ctx.require_at(&self.prompt)?;
            let branch_lifecycle = ctx.require_at(&self.branch_lifecycle)?;
            let session_scope = ctx.require_at(&self.session_scope)?;
            let approval = ctx.require_at(&self.approval)?;
            let registry = ctx.require_at(&self.registry)?;
            let binding = ctx.require_at(&self.binding)?;
            let permission_state = ctx.get_at(&self.permission_state);
            let prompt_snapshot = ctx.get_at(&self.prompt_snapshot);
            let environments = self.environments.as_ref().and_then(|key| ctx.get_at(key));
            let questions = self.questions.as_ref().and_then(|key| ctx.get_at(key));
            let session_config = session_scope
                .describe()
                .map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(
                        format!("Session description unavailable: {error}").into(),
                    ))
                })?
                .config;
            let loading = branch_lifecycle.phase() == BranchPhase::Loading
                || session_scope.phase() == SessionPhase::Loading;
            let identity = branch_lifecycle.identity();
            let lifecycle = ctx.cancellation_token();
            let (provider_service, progress_cell) = external_model_provider(lifecycle.clone());
            let state = Arc::new(RunnerState {
                session_id: identity.session_id,
                branch_id: identity.branch_id,
                driver_id: binding.driver_id.clone(),
                generation: binding.generation,
                prior_history: binding.prior_history,
                session_config,
                branch_lifecycle: branch_lifecycle.clone(),
                session_scope,
                timeline,
                dispatcher: dispatcher.clone(),
                tool_binding,
                prompt,
                approval,
                questions,
                permission_state,
                prompt_snapshot,
                environments,
                registry,
                loop_cell: Arc::new(StateCell::new(LoopSnapshot::default())),
                progress_cell,
                lifecycle: lifecycle.clone(),
                tasks: TaskTracker::new(),
                closed: AtomicBool::new(false),
                ending: AtomicBool::new(false),
                interrupted_at: AtomicU64::new(0),
                turn: Mutex::new(if loading {
                    TurnSlot::Loading
                } else {
                    TurnSlot::Idle
                }),
                pending: Mutex::new(Vec::new()),
                claimed: Mutex::new(HashSet::new()),
                messages: Mutex::new(HashMap::new()),
                cursor: Mutex::new(CursorState::default()),
            });

            let runner = state.clone();
            let submission_runner = state.clone();
            let loop_service = external_agent_loop(
                state.loop_cell.clone(),
                branch_lifecycle,
                lifecycle,
                move |id, reason| runner.stop_turn(id, reason),
                move |line, input_id, reason| {
                    submission_runner.stop_submission(line, input_id, reason)
                },
            );

            let teardown = state.clone();
            ctx.effect(move || async move {
                teardown.closed.store(true, Ordering::Release);
                if let Some(turn) = teardown.turn.lock().unwrap().running() {
                    turn.cancel.cancel();
                }
                teardown.lifecycle.cancel();
                teardown.tasks.close();
                teardown.tasks.wait().await;
                teardown.close_external_session().await
            })?;

            let reader = state.clone();
            let consumer = state.clone();
            dispatcher
                .consume(
                    ctx,
                    EXTERNAL_PROXY_BRANCH_PART.into(),
                    [
                        "input/message".into(),
                        "input/applied".into(),
                        "input/consumed".into(),
                        "input/deleted".into(),
                        "branch/end".into(),
                        "stop/interrupt".into(),
                        "turn/start".into(),
                        "turn/end".into(),
                        format!("{CURSOR_EXTENSION_DOMAIN}/{CURSOR_EXTENSION_NAME}"),
                    ]
                    .to_vec(),
                    Arc::new(move || {
                        let reader = reader.clone();
                        Box::pin(async move { reader.rebuild().await })
                    }),
                    Arc::new(move |event| {
                        let consumer = consumer.clone();
                        Box::pin(async move { consumer.on_event(event) })
                    }),
                )
                .await?;

            if loading {
                let session = ctx.require_at(&self.session_lifecycle)?;
                let owner = state.clone();
                state.tasks.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = owner.lifecycle.cancelled() => {}
                        _ = owner.branch_lifecycle.closing() => {}
                        _ = session.closing() => {}
                        result = owner.activate(&session) => {
                            if let Err(error) = result {
                                owner.dispatcher.fail(error.into());
                            }
                        }
                    }
                });
            }
            ctx.provide_at(self.agent_loop.clone(), loop_service)?;
            ctx.provide_at(self.model_provider.clone(), provider_service)?;
            Ok(Effect::Done)
        })
    }
}
