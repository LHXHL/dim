use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use dim_agent_capabilities::agent_loop::external_agent::{
    CommitBatchReply, CommitBatchRequest, EmitProgressReply, EmitProgressRequest,
    ExternalAgentError, ExternalApprovalDecision, ExternalStepFact, ProgressKind,
    RequestApprovalReply, RequestApprovalRequest, RequestQuestionReply, RequestQuestionRequest,
};
use dim_agent_capabilities::environment::{SessionEnvironments, managed_parent};
use dim_agent_capabilities::host::cancelled_on;
use dim_agent_capabilities::model_provider::{ModelProgress, ToolProgress};
use dim_agent_capabilities::permission::approval::{
    AdmitError, Approval, PromptRequest, prompt_with_recheck,
};
use dim_agent_questions::{
    AskQuestionsError, AskQuestionsRequest, Questions, register_interactive_question,
};
use dim_agent_runtime::{AgentError, Names, StateCell, Timeline};
use dim_agent_types::{
    ApprovalSource, EventDraft, EventKind, FinishReason, ModelOutputEndData, ModelOutputOutcome,
    ModelStartData, ModelUsageData, TextData, ThinkingData, ToolCall, ToolCallData, ToolCallResult,
    ToolCompletedData, ToolResult, ToolResultData, ToolUseData, ToolUseStartData, TurnEndData,
    TurnOutcome,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::HostDispatch;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_PROGRESS_BUFFER_BYTES: usize = 256 * 1024;

#[derive(Clone)]
struct ToolBatchState {
    call_event_id: String,
    request_id: String,
    call_order: Vec<String>,
    open_calls: HashSet<String>,
    completed_calls: HashSet<String>,
}

#[derive(Clone)]
struct TurnCommitState {
    current_request_id: String,
    model_open: bool,
    started_tool_uses: HashMap<String, String>,
    started_tool_order: Vec<String>,
    seen_call_ids: HashSet<String>,
    call_to_batch: HashMap<String, String>,
    open_batches: HashMap<String, ToolBatchState>,
    open_batch_order: Vec<String>,
}

impl TurnCommitState {
    fn new(initial_request_id: String) -> Self {
        Self {
            current_request_id: initial_request_id,
            model_open: true,
            started_tool_uses: HashMap::new(),
            started_tool_order: Vec::new(),
            seen_call_ids: HashSet::new(),
            call_to_batch: HashMap::new(),
            open_batches: HashMap::new(),
            open_batch_order: Vec::new(),
        }
    }

    fn ensure_model_open(
        &mut self,
        turn_id: &str,
        drafts: &mut Vec<EventDraft>,
    ) -> Result<(), ExternalAgentError> {
        if self.model_open {
            return Ok(());
        }
        if !self.open_batches.is_empty() {
            return Err(ExternalAgentError::InvalidInput {
                message: "cannot emit new model output while tool calls remain unresolved".into(),
            });
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        self.current_request_id = request_id.clone();
        self.model_open = true;
        drafts.push(EventDraft::from(EventKind::ModelStart(ModelStartData {
            turn_id: turn_id.to_owned(),
            request_id,
        })));
        Ok(())
    }
}

pub(crate) struct ActiveTurn {
    pub driver_generation: u64,
    pub turn_id: String,
    pub branch_id: String,
    pub timeline: Arc<Timeline>,
    pub approval: Arc<Approval>,
    pub environments: Option<Arc<SessionEnvironments>>,
    pub execution_env: String,
    pub questions: Option<Arc<Questions>>,
    pub progress: Arc<StateCell<ModelProgress>>,
    pub cancel: CancellationToken,
    pub driver_failed: Arc<Mutex<Option<String>>>,
    pub driver_failed_notify: Arc<Notify>,
    admission_closed: AtomicBool,
    in_flight_callbacks: AtomicUsize,
    callbacks_drained: Notify,
    progress_bytes: AtomicUsize,
    commit_state: Mutex<TurnCommitState>,
}

impl ActiveTurn {
    #[expect(
        clippy::too_many_arguments,
        reason = "one field per capability handle bound to an active external turn"
    )]
    pub(crate) fn new(
        driver_generation: u64,
        turn_id: String,
        initial_request_id: String,
        branch_id: String,
        timeline: Arc<Timeline>,
        approval: Arc<Approval>,
        environments: Option<Arc<SessionEnvironments>>,
        execution_env: String,
        questions: Option<Arc<Questions>>,
        progress: Arc<StateCell<ModelProgress>>,
        cancel: CancellationToken,
        driver_failed: Arc<Mutex<Option<String>>>,
        driver_failed_notify: Arc<Notify>,
    ) -> Self {
        Self {
            driver_generation,
            turn_id,
            branch_id,
            timeline,
            approval,
            environments,
            execution_env,
            questions,
            progress,
            cancel,
            driver_failed,
            driver_failed_notify,
            admission_closed: AtomicBool::new(false),
            in_flight_callbacks: AtomicUsize::new(0),
            callbacks_drained: Notify::new(),
            progress_bytes: AtomicUsize::new(0),
            commit_state: Mutex::new(TurnCommitState::new(initial_request_id)),
        }
    }

    pub(crate) fn close_admission(&self) {
        self.admission_closed.store(true, Ordering::Release);
    }

    fn check_managed_target(&self, target: &str) -> Result<(), String> {
        let Some(environments) = self.environments.as_deref() else {
            return Ok(());
        };
        if managed_parent(environments).is_none() {
            return Ok(());
        }
        environments
            .get()
            .resolve(Some(target))
            .map(|_| ())
            .map_err(|error| {
                format!(
                    "environment `{target}` is no longer available in the parent session: {error}"
                )
            })
    }

    fn resolve_managed_approval_target(
        &self,
        requested_env: Option<&str>,
    ) -> Option<Result<String, String>> {
        let environments = self.environments.as_deref()?;
        managed_parent(environments)?;
        if let Some(requested) = requested_env
            .map(str::trim)
            .filter(|value| !value.is_empty())
            && requested != self.execution_env
        {
            return Some(Err(format!(
                "approval target `{requested}` conflicts with the turn's execution environment `{}`",
                self.execution_env
            )));
        }
        let target = self.execution_env.clone();
        Some(self.check_managed_target(&target).map(|()| target))
    }

    pub(crate) async fn wait_callbacks_drained(&self) {
        loop {
            let notified = self.callbacks_drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_callbacks.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn take_settlement_drafts(
        &self,
        model_outcome: ModelOutputOutcome,
        turn_outcome: TurnOutcome,
        unresolved_reason: &str,
    ) -> (Vec<EventDraft>, TurnEndData) {
        let mut state = self.commit_state.lock().unwrap();
        let mut drafts = Vec::new();
        if state.model_open {
            let request_id = state.current_request_id.clone();
            drafts.push(EventDraft::from(EventKind::ModelOutputEnd(
                ModelOutputEndData {
                    turn_id: self.turn_id.clone(),
                    request_id: request_id.clone(),
                    outcome: model_outcome,
                },
            )));
            state.model_open = false;
            if !state.started_tool_uses.is_empty() {
                let started_order = std::mem::take(&mut state.started_tool_order);
                let results: Vec<ToolCallResult> = started_order
                    .into_iter()
                    .filter(|call_id| state.started_tool_uses.remove(call_id).is_some())
                    .map(|call_id| ToolCallResult {
                        call_id,
                        result: ToolResult::error(unresolved_reason),
                    })
                    .collect();
                if !results.is_empty() {
                    drafts.push(EventDraft::from(EventKind::ToolResult(ToolResultData {
                        turn_id: self.turn_id.clone(),
                        request_id,
                        call_event_id: None,
                        results,
                    })));
                }
            }
        }
        let batch_order = std::mem::take(&mut state.open_batch_order);
        for call_event_id in batch_order {
            let Some(batch) = state.open_batches.remove(&call_event_id) else {
                continue;
            };
            let results: Vec<ToolCallResult> = batch
                .call_order
                .into_iter()
                .filter(|call_id| batch.open_calls.contains(call_id))
                .map(|call_id| {
                    state.call_to_batch.remove(&call_id);
                    ToolCallResult {
                        call_id,
                        result: ToolResult::error(unresolved_reason),
                    }
                })
                .collect();
            if !results.is_empty() {
                drafts.push(EventDraft::from(EventKind::ToolResult(ToolResultData {
                    turn_id: self.turn_id.clone(),
                    request_id: batch.request_id,
                    call_event_id: Some(batch.call_event_id),
                    results,
                })));
            }
        }
        (
            drafts,
            TurnEndData {
                turn_id: self.turn_id.clone(),
                outcome: turn_outcome,
            },
        )
    }

    fn current_request_id(&self) -> String {
        self.commit_state.lock().unwrap().current_request_id.clone()
    }
}

struct AdmittedTurn {
    turn: Arc<ActiveTurn>,
}

impl Drop for AdmittedTurn {
    fn drop(&mut self) {
        if self.turn.in_flight_callbacks.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.turn.callbacks_drained.notify_waiters();
        }
    }
}

struct DriverEntry {
    dispatch: Arc<dyn HostDispatch>,
    retired: CancellationToken,
}

pub(crate) struct ExternalTurnRegistry {
    turns: Mutex<HashMap<String, Arc<ActiveTurn>>>,
    drivers: Mutex<HashMap<u64, DriverEntry>>,
    #[cfg(feature = "testing")]
    driver_unload_hold: Mutex<Option<Arc<crate::UnregisteredRemovalHold>>>,
}

impl ExternalTurnRegistry {
    pub(crate) fn new() -> Self {
        Self {
            turns: Mutex::new(HashMap::new()),
            drivers: Mutex::new(HashMap::new()),
            #[cfg(feature = "testing")]
            driver_unload_hold: Mutex::new(None),
        }
    }

    pub(crate) fn register_driver(&self, generation: u64, dispatch: Arc<dyn HostDispatch>) {
        self.drivers.lock().unwrap().insert(
            generation,
            DriverEntry {
                dispatch,
                retired: CancellationToken::new(),
            },
        );
    }

    pub(crate) fn dispatch_for_generation(&self, generation: u64) -> Option<Arc<dyn HostDispatch>> {
        self.drivers
            .lock()
            .unwrap()
            .get(&generation)
            .map(|entry| entry.dispatch.clone())
    }

    pub(crate) fn driver_handle_for_generation(
        &self,
        generation: u64,
    ) -> Option<(Arc<dyn HostDispatch>, CancellationToken)> {
        self.drivers
            .lock()
            .unwrap()
            .get(&generation)
            .map(|entry| (entry.dispatch.clone(), entry.retired.clone()))
    }

    pub(crate) fn register(&self, turn: Arc<ActiveTurn>) {
        self.turns
            .lock()
            .unwrap()
            .insert(turn.turn_id.clone(), turn);
    }

    pub(crate) fn get(&self, turn_id: &str) -> Option<Arc<ActiveTurn>> {
        self.turns.lock().unwrap().get(turn_id).cloned()
    }

    pub(crate) fn unregister(&self, turn_id: &str) -> Option<Arc<ActiveTurn>> {
        let turn = self.turns.lock().unwrap().remove(turn_id);
        if let Some(turn) = &turn {
            turn.close_admission();
        }
        turn
    }

    fn admit(&self, turn_id: &str) -> Option<AdmittedTurn> {
        let turns = self.turns.lock().unwrap();
        let turn = turns.get(turn_id)?.clone();
        if turn.admission_closed.load(Ordering::Acquire) || turn.cancel.is_cancelled() {
            return None;
        }
        turn.in_flight_callbacks.fetch_add(1, Ordering::AcqRel);
        Some(AdmittedTurn { turn })
    }

    pub(crate) fn retire_driver(&self, generation: u64, reason: &str) {
        if let Some(entry) = self.drivers.lock().unwrap().remove(&generation) {
            entry.retired.cancel();
        }
        let affected: Vec<Arc<ActiveTurn>> = {
            let mut turns = self.turns.lock().unwrap();
            let matching: Vec<String> = turns
                .iter()
                .filter(|(_, turn)| turn.driver_generation == generation)
                .map(|(id, _)| id.clone())
                .collect();
            matching
                .into_iter()
                .filter_map(|id| turns.remove(&id))
                .collect()
        };
        for turn in affected {
            turn.close_admission();
            {
                let mut failed = turn.driver_failed.lock().unwrap();
                if failed.is_none() {
                    *failed = Some(reason.to_owned());
                }
            }
            turn.driver_failed_notify.notify_waiters();
            turn.cancel.cancel();
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_driver_unload(&self) -> Arc<crate::UnregisteredRemovalHold> {
        let hold = Arc::new(crate::UnregisteredRemovalHold::default());
        *self.driver_unload_hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    #[cfg(feature = "testing")]
    pub(crate) async fn wait_driver_unload_hold(&self) {
        let hold = self.driver_unload_hold.lock().unwrap().take();
        if let Some(hold) = hold {
            hold.reached.notify_waiters();
            hold.release.notified().await;
        }
    }
}

pub struct ExternalTurnSink(Arc<ExternalTurnRegistry>);

#[rutis::service(name = "externalTurnSink")]
impl ExternalTurnSink {
    pub async fn emit_progress(
        &self,
        request: EmitProgressRequest,
    ) -> Result<EmitProgressReply, ExternalAgentError> {
        let Some(admitted) = self.0.admit(&request.turn_id) else {
            return Ok(EmitProgressReply {});
        };
        let turn = &admitted.turn;
        if request.delta.is_empty() {
            return Ok(EmitProgressReply {});
        }
        let delta = take_bounded_utf8(&turn.progress_bytes, &request.delta);
        if delta.is_empty() {
            return Ok(EmitProgressReply {});
        }
        let mut progress = turn.progress.get();
        progress.turn_id = Some(turn.turn_id.clone());
        progress.request_id = Some(turn.current_request_id());
        match request.kind {
            ProgressKind::Text => {
                if progress.text_part_id.as_deref() != Some(request.part_id.as_str()) {
                    progress.text_part_id = Some(request.part_id);
                    progress.text.clear();
                    progress.text_offset = 0;
                }
                progress.text.push_str(delta);
            }
            ProgressKind::Thinking => {
                if progress.thinking_part_id.as_deref() != Some(request.part_id.as_str()) {
                    progress.thinking_part_id = Some(request.part_id);
                    progress.thinking_started_at = Some(dim_agent_runtime::core::unix_millis());
                    progress.thinking.clear();
                    progress.thinking_offset = 0;
                }
                progress.thinking.push_str(delta);
            }
            ProgressKind::ToolOutput => {
                let call_id = request.call_id.unwrap_or(request.part_id);
                if let Some(existing) = progress
                    .tools
                    .iter_mut()
                    .find(|tool| tool.call_id == call_id)
                {
                    existing.arguments.push_str(delta);
                } else {
                    progress.tools.push(ToolProgress {
                        call_id,
                        name: String::new(),
                        arguments: delta.to_owned(),
                    });
                }
            }
        }
        turn.progress.set(progress);
        Ok(EmitProgressReply {})
    }

    pub async fn commit_batch(
        &self,
        request: CommitBatchRequest,
    ) -> Result<CommitBatchReply, ExternalAgentError> {
        let admitted = self
            .0
            .admit(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
        let turn = &admitted.turn;
        if request.events.is_empty() {
            return Ok(CommitBatchReply {});
        }
        let mut commit_state = turn.commit_state.lock().unwrap();
        if turn.admission_closed.load(Ordering::Acquire) || turn.cancel.is_cancelled() {
            return Err(turn_inactive(&request.turn_id));
        }
        let mut staged = commit_state.clone();
        let drafts = stage_step_facts(&turn.turn_id, &mut staged, request.events)?;
        turn.timeline
            .append_batch(drafts)
            .map_err(|error| match error {
                AgentError::Closed(_) | AgentError::Cancelled(_) | AgentError::BranchEnded(_) => {
                    turn_inactive(&request.turn_id)
                }
                other => ExternalAgentError::ProcessFailed {
                    message: other.to_string(),
                },
            })?;
        *commit_state = staged;
        Ok(CommitBatchReply {})
    }

    pub async fn request_approval(
        &self,
        request: RequestApprovalRequest,
    ) -> Result<RequestApprovalReply, ExternalAgentError> {
        let admitted = self
            .0
            .admit(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
        let turn = &admitted.turn;
        if request.call.name.trim().is_empty() {
            return Err(ExternalAgentError::InvalidInput {
                message: "approval call.name must not be empty".into(),
            });
        }
        if request.reason.trim().is_empty() {
            return Err(ExternalAgentError::InvalidInput {
                message: "approval reason must not be empty".into(),
            });
        }
        let (canonical_env, managed_target) =
            match turn.resolve_managed_approval_target(request.env.as_deref()) {
                Some(Ok(target)) => (Some(target.clone()), Some(target)),
                Some(Err(reason)) => {
                    return Ok(RequestApprovalReply {
                        decision: ExternalApprovalDecision::Deny,
                        reason: Some(reason),
                    });
                }
                None => (request.env, None),
            };
        let cancel = turn.cancel.child_token();
        let prompt = PromptRequest {
            call: request.call,
            source: ApprovalSource::Tool {
                turn_id: turn.turn_id.clone(),
                request_id: turn.current_request_id(),
                call_id: uuid::Uuid::new_v4().to_string(),
            },
            reason: request.reason,
            risk: None,
            env: canonical_env,
        };
        let outcome = match managed_target {
            Some(target) => {
                prompt_with_recheck(&turn.approval, prompt, cancelled_on(&cancel), || {
                    turn.check_managed_target(&target).err()
                })
                .await
            }
            None => turn.approval.prompt(prompt, cancelled_on(&cancel)).await,
        };
        match outcome {
            Ok(()) => Ok(RequestApprovalReply {
                decision: ExternalApprovalDecision::Allow,
                reason: None,
            }),
            Err(AdmitError::Denied { reason }) => Ok(RequestApprovalReply {
                decision: ExternalApprovalDecision::Deny,
                reason: Some(reason),
            }),
            Err(AdmitError::Cancelled { reason }) => {
                Err(ExternalAgentError::TurnInactive { message: reason })
            }
            Err(AdmitError::Closed) => Err(ExternalAgentError::TurnInactive {
                message: "branch is closed".into(),
            }),
        }
    }

    pub async fn request_question(
        &self,
        request: RequestQuestionRequest,
    ) -> Result<RequestQuestionReply, ExternalAgentError> {
        let admitted = self
            .0
            .admit(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
        let turn = &admitted.turn;
        let questions = turn
            .questions
            .clone()
            .ok_or_else(|| ExternalAgentError::Unsupported {
                message: "Questions service is not available on this session".into(),
            })?;
        let call_id = uuid::Uuid::new_v4().to_string();
        let Value::Object(input) = serde_json::to_value(json!({ "questions": &request.questions }))
            .map_err(|error| ExternalAgentError::InvalidInput {
                message: error.to_string(),
            })?
        else {
            return Err(ExternalAgentError::InvalidInput {
                message: "questions input must be an object".into(),
            });
        };
        let (waiter, call_event_id, call_request_id, published_sequence) = {
            let mut commit_state = turn.commit_state.lock().unwrap();
            if turn.admission_closed.load(Ordering::Acquire) || turn.cancel.is_cancelled() {
                return Err(turn_inactive(&request.turn_id));
            }
            let mut staged = commit_state.clone();
            let drafts = stage_step_facts(
                &turn.turn_id,
                &mut staged,
                vec![ExternalStepFact::ToolCall {
                    calls: vec![ToolCall {
                        id: call_id.clone(),
                        name: "ask_user".into(),
                        input,
                    }],
                }],
            )?;
            let call_event_id = staged
                .call_to_batch
                .get(&call_id)
                .cloned()
                .expect("staged ask_user call has call_event_id");
            let call_request_id = staged.current_request_id.clone();
            let waiter = register_interactive_question(
                &questions,
                AskQuestionsRequest {
                    branch_id: turn.branch_id.clone(),
                    request_id: call_request_id.clone(),
                    call_id: call_id.clone(),
                    questions: request.questions,
                },
            )
            .map_err(|error| match error {
                AskQuestionsError::InvalidInput { message } => {
                    ExternalAgentError::InvalidInput { message }
                }
                AskQuestionsError::NonInteractive { message } => {
                    ExternalAgentError::Unsupported { message }
                }
                AskQuestionsError::Cancelled { message }
                | AskQuestionsError::Closed { message } => {
                    ExternalAgentError::TurnInactive { message }
                }
            })?;
            let appended = turn
                .timeline
                .append_batch(drafts)
                .map_err(|error| match error {
                    AgentError::Closed(_)
                    | AgentError::Cancelled(_)
                    | AgentError::BranchEnded(_) => turn_inactive(&request.turn_id),
                    other => ExternalAgentError::ProcessFailed {
                        message: other.to_string(),
                    },
                })?;
            let sequence = appended
                .last()
                .expect("ask_user batch contains ToolCall")
                .sequence;
            *commit_state = staged;
            (waiter, call_event_id, call_request_id, sequence)
        };
        let cancel = turn.cancel.child_token();
        let published = tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            result = turn.timeline.published(published_sequence) => result.is_ok(),
        };
        if published {
            waiter.notify_published();
        }
        let outcome = waiter.wait(&cancel).await;
        match outcome {
            Ok(reply) => {
                let structured = serde_json::to_value(json!({
                    "answers": reply.answers.as_deref().unwrap_or(&[]),
                    "declined": reply.declined,
                }))
                .ok()
                .and_then(|value| value.as_object().cloned());
                let tool_result = ToolResult {
                    structured_content: structured,
                    is_error: reply.is_error,
                    ..ToolResult::text(reply.result_text)
                };
                append_question_tool_result(
                    turn,
                    &call_request_id,
                    &call_event_id,
                    call_id,
                    tool_result,
                );
                Ok(RequestQuestionReply {
                    answers: reply.answers,
                    declined: reply.declined,
                })
            }
            Err(error) => {
                append_question_tool_result(
                    turn,
                    &call_request_id,
                    &call_event_id,
                    call_id,
                    ToolResult::error(error.to_string()),
                );
                Err(match error {
                    AskQuestionsError::InvalidInput { message } => {
                        ExternalAgentError::InvalidInput { message }
                    }
                    AskQuestionsError::NonInteractive { message } => {
                        ExternalAgentError::Unsupported { message }
                    }
                    AskQuestionsError::Cancelled { message }
                    | AskQuestionsError::Closed { message } => {
                        ExternalAgentError::TurnInactive { message }
                    }
                })
            }
        }
    }
}

fn append_question_tool_result(
    turn: &ActiveTurn,
    request_id: &str,
    call_event_id: &str,
    call_id: String,
    result: ToolResult,
) {
    let mut commit_state = turn.commit_state.lock().unwrap();
    let _ = turn
        .timeline
        .append(EventDraft::from(EventKind::ToolResult(ToolResultData {
            turn_id: turn.turn_id.clone(),
            request_id: request_id.to_owned(),
            call_event_id: Some(call_event_id.to_owned()),
            results: vec![ToolCallResult {
                call_id: call_id.clone(),
                result,
            }],
        })));
    commit_state.call_to_batch.remove(&call_id);
    if let Some(batch) = commit_state.open_batches.get_mut(call_event_id) {
        batch.open_calls.remove(&call_id);
        if batch.open_calls.is_empty() {
            commit_state.open_batches.remove(call_event_id);
            commit_state
                .open_batch_order
                .retain(|id| id != call_event_id);
        }
    }
}

fn take_bounded_utf8<'a>(used: &AtomicUsize, delta: &'a str) -> &'a str {
    let mut current = used.load(Ordering::Acquire);
    loop {
        if current >= MAX_PROGRESS_BUFFER_BYTES {
            return "";
        }
        let remaining = MAX_PROGRESS_BUFFER_BYTES - current;
        let allowed = if delta.len() <= remaining {
            delta
        } else {
            let mut end = remaining;
            while end > 0 && !delta.is_char_boundary(end) {
                end -= 1;
            }
            &delta[..end]
        };
        if allowed.is_empty() {
            return "";
        }
        match used.compare_exchange_weak(
            current,
            current + allowed.len(),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return allowed,
            Err(next) => current = next,
        }
    }
}

fn stage_step_facts(
    turn_id: &str,
    staged: &mut TurnCommitState,
    facts: Vec<ExternalStepFact>,
) -> Result<Vec<EventDraft>, ExternalAgentError> {
    let mut drafts = Vec::with_capacity(facts.len());
    for fact in facts {
        match fact {
            ExternalStepFact::Thinking { delta } => {
                staged.ensure_model_open(turn_id, &mut drafts)?;
                drafts.push(EventDraft::from(EventKind::Thinking(ThinkingData {
                    turn_id: turn_id.to_owned(),
                    request_id: staged.current_request_id.clone(),
                    delta,
                })));
            }
            ExternalStepFact::Text { delta } => {
                staged.ensure_model_open(turn_id, &mut drafts)?;
                drafts.push(EventDraft::from(EventKind::Text(TextData {
                    turn_id: turn_id.to_owned(),
                    request_id: staged.current_request_id.clone(),
                    delta,
                })));
            }
            ExternalStepFact::ToolUseStart { call_id, name } => {
                if call_id.trim().is_empty() || name.trim().is_empty() {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_use_start requires non-empty callId and name".into(),
                    });
                }
                staged.ensure_model_open(turn_id, &mut drafts)?;
                if staged.seen_call_ids.contains(&call_id)
                    || staged.started_tool_uses.contains_key(&call_id)
                {
                    return Err(ExternalAgentError::InvalidInput {
                        message: format!("duplicate tool callId `{call_id}`"),
                    });
                }
                staged
                    .started_tool_uses
                    .insert(call_id.clone(), name.clone());
                staged.started_tool_order.push(call_id.clone());
                drafts.push(EventDraft::from(EventKind::ToolUseStart(
                    ToolUseStartData {
                        turn_id: turn_id.to_owned(),
                        request_id: staged.current_request_id.clone(),
                        call_id,
                        name,
                    },
                )));
            }
            ExternalStepFact::ToolCall { calls } => {
                if calls.is_empty()
                    || calls
                        .iter()
                        .any(|call| call.id.trim().is_empty() || call.name.trim().is_empty())
                {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_call requires non-empty calls with id and name".into(),
                    });
                }
                staged.ensure_model_open(turn_id, &mut drafts)?;
                let mut batch_ids = HashSet::with_capacity(calls.len());
                for call in &calls {
                    if !batch_ids.insert(call.id.clone()) || staged.seen_call_ids.contains(&call.id)
                    {
                        return Err(ExternalAgentError::InvalidInput {
                            message: format!("duplicate tool callId `{}`", call.id),
                        });
                    }
                    if let Some(started_name) = staged.started_tool_uses.get(&call.id)
                        && started_name != &call.name
                    {
                        return Err(ExternalAgentError::InvalidInput {
                            message: format!(
                                "tool_call `{}` name `{}` does not match tool_use_start `{started_name}`",
                                call.id, call.name
                            ),
                        });
                    }
                }
                for started_id in staged.started_tool_uses.keys() {
                    if !batch_ids.contains(started_id) {
                        return Err(ExternalAgentError::InvalidInput {
                            message: format!("tool_call omits started tool callId `{started_id}`"),
                        });
                    }
                }
                let request_id = staged.current_request_id.clone();
                for call in &calls {
                    if staged.started_tool_uses.remove(&call.id).is_none() {
                        drafts.push(EventDraft::from(EventKind::ToolUseStart(
                            ToolUseStartData {
                                turn_id: turn_id.to_owned(),
                                request_id: request_id.clone(),
                                call_id: call.id.clone(),
                                name: call.name.clone(),
                            },
                        )));
                    }
                    drafts.push(EventDraft::from(EventKind::ToolUse(ToolUseData {
                        turn_id: turn_id.to_owned(),
                        request_id: request_id.clone(),
                        call: call.clone(),
                    })));
                }
                staged.started_tool_order.clear();
                drafts.push(EventDraft::from(EventKind::ModelOutputEnd(
                    ModelOutputEndData {
                        turn_id: turn_id.to_owned(),
                        request_id: request_id.clone(),
                        outcome: ModelOutputOutcome::Completed {
                            finish_reason: FinishReason::ToolUse,
                        },
                    },
                )));
                staged.model_open = false;

                let call_event_id = uuid::Uuid::now_v7().to_string();
                let call_order: Vec<String> = calls.iter().map(|call| call.id.clone()).collect();
                for call_id in &call_order {
                    staged.seen_call_ids.insert(call_id.clone());
                    staged
                        .call_to_batch
                        .insert(call_id.clone(), call_event_id.clone());
                }
                staged.open_batch_order.push(call_event_id.clone());
                staged.open_batches.insert(
                    call_event_id.clone(),
                    ToolBatchState {
                        call_event_id: call_event_id.clone(),
                        request_id: request_id.clone(),
                        call_order,
                        open_calls: batch_ids,
                        completed_calls: HashSet::new(),
                    },
                );
                drafts.push(
                    EventDraft::from(EventKind::ToolCall(ToolCallData {
                        turn_id: turn_id.to_owned(),
                        request_id,
                        calls,
                    }))
                    .with_id(call_event_id),
                );
            }
            ExternalStepFact::ToolCompleted { call_id, result } => {
                if call_id.trim().is_empty() {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_completed requires non-empty callId".into(),
                    });
                }
                let Some(call_event_id) = staged.call_to_batch.get(&call_id).cloned() else {
                    return Err(ExternalAgentError::InvalidInput {
                        message: format!(
                            "tool_completed references unknown or closed callId `{call_id}`"
                        ),
                    });
                };
                let batch = staged
                    .open_batches
                    .get_mut(&call_event_id)
                    .expect("call_to_batch points to an open batch");
                if !batch.open_calls.contains(&call_id)
                    || !batch.completed_calls.insert(call_id.clone())
                {
                    return Err(ExternalAgentError::InvalidInput {
                        message: format!(
                            "tool_completed duplicate or already closed for callId `{call_id}`"
                        ),
                    });
                }
                drafts.push(EventDraft::from(EventKind::ToolCompleted(
                    ToolCompletedData {
                        turn_id: turn_id.to_owned(),
                        request_id: batch.request_id.clone(),
                        call_id,
                        result,
                        call_event_id,
                    },
                )));
            }
            ExternalStepFact::ToolResult { results } => {
                if results.is_empty() || results.iter().any(|item| item.call_id.trim().is_empty()) {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_result requires non-empty results with callId".into(),
                    });
                }
                let mut result_ids = HashSet::with_capacity(results.len());
                let mut target_batch: Option<String> = None;
                for item in &results {
                    if !result_ids.insert(item.call_id.clone()) {
                        return Err(ExternalAgentError::InvalidInput {
                            message: format!(
                                "tool_result contains duplicate callId `{}`",
                                item.call_id
                            ),
                        });
                    }
                    let Some(batch_id) = staged.call_to_batch.get(&item.call_id) else {
                        return Err(ExternalAgentError::InvalidInput {
                            message: format!(
                                "tool_result references unknown or closed callId `{}`",
                                item.call_id
                            ),
                        });
                    };
                    match &target_batch {
                        None => target_batch = Some(batch_id.clone()),
                        Some(existing) if existing != batch_id => {
                            return Err(ExternalAgentError::InvalidInput {
                                message:
                                    "tool_result entries must belong to a single tool_call event"
                                        .into(),
                            });
                        }
                        Some(_) => {}
                    }
                }
                let call_event_id = target_batch.expect("non-empty results have a batch");
                let request_id = {
                    let batch = staged
                        .open_batches
                        .get_mut(&call_event_id)
                        .expect("target batch is open");
                    for call_id in &result_ids {
                        if !batch.open_calls.remove(call_id) {
                            return Err(ExternalAgentError::InvalidInput {
                                message: format!(
                                    "tool_result references already closed callId `{call_id}`"
                                ),
                            });
                        }
                        staged.call_to_batch.remove(call_id);
                    }
                    let request_id = batch.request_id.clone();
                    if batch.open_calls.is_empty() {
                        staged.open_batches.remove(&call_event_id);
                        staged.open_batch_order.retain(|id| id != &call_event_id);
                    }
                    request_id
                };
                let mapped = results
                    .into_iter()
                    .map(|item| ToolCallResult {
                        call_id: item.call_id,
                        result: item.result,
                    })
                    .collect();
                drafts.push(EventDraft::from(EventKind::ToolResult(ToolResultData {
                    turn_id: turn_id.to_owned(),
                    request_id,
                    call_event_id: Some(call_event_id),
                    results: mapped,
                })));
            }
            ExternalStepFact::ModelUsage { usage } => {
                drafts.push(EventDraft::from(EventKind::ModelUsage(ModelUsageData {
                    turn_id: turn_id.to_owned(),
                    request_id: staged.current_request_id.clone(),
                    usage,
                })));
            }
        }
    }
    Ok(drafts)
}

fn turn_inactive(turn_id: &str) -> ExternalAgentError {
    ExternalAgentError::TurnInactive {
        message: format!("turn `{turn_id}` is not active"),
    }
}

pub(crate) struct ExternalTurnSinkPlugin {
    registry: Key<ExternalTurnRegistry>,
    sink: Key<ExternalTurnSink>,
}

impl ExternalTurnSinkPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            registry: names.key()?,
            sink: names.key()?,
        })
    }
}

impl DynPlugin for ExternalTurnSinkPlugin {
    fn name(&self) -> &str {
        "ExternalTurnSink"
    }

    fn injects(&self) -> Vec<TypeKey> {
        Vec::new()
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let registry = Arc::new(ExternalTurnRegistry::new());
            let sink = Arc::new(ExternalTurnSink(registry.clone()));
            ctx.provide_at(self.registry.clone(), registry)?;
            ctx.provide_at(self.sink.clone(), sink)?;
            Ok(Effect::Done)
        })
    }
}
