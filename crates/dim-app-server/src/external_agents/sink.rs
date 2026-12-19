use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dim_agent_capabilities::approval::{AdmitError, Approval, PromptRequest};
use dim_agent_capabilities::external_agent::{
    CommitBatchReply, CommitBatchRequest, EmitProgressReply, EmitProgressRequest,
    ExternalAgentError, ExternalApprovalDecision, ExternalStepFact, ProgressKind,
    RequestApprovalReply, RequestApprovalRequest, RequestQuestionReply, RequestQuestionRequest,
};
use dim_agent_capabilities::host::cancelled_on;
use dim_agent_capabilities::model_provider::{ModelProgress, ToolProgress};
use dim_agent_questions::{
    AskQuestionsError, AskQuestionsRequest, Questions, register_interactive_question,
};
use dim_agent_runtime::{AgentError, Names, StateCell, Timeline};
use dim_agent_types::{
    BranchSource, EventDraft, EventKind, ModelUsageData, TextData, ThinkingData, ToolCall,
    ToolCallData, ToolCallResult, ToolCompletedData, ToolResult, ToolResultData, ToolUseStartData,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct CallEventIds {
    by_call_id: HashMap<String, String>,
    last: Option<String>,
}

pub(crate) struct ActiveTurn {
    pub driver_id: String,
    pub turn_id: String,
    pub request_id: String,
    pub branch_id: String,
    pub timeline: Arc<Timeline>,
    pub approval: Arc<Approval>,
    pub questions: Option<Arc<Questions>>,
    pub progress: Arc<StateCell<ModelProgress>>,
    pub cancel: CancellationToken,
    pub driver_failed: Arc<Mutex<Option<String>>>,
    call_event_ids: Mutex<CallEventIds>,
}

impl ActiveTurn {
    #[expect(
        clippy::too_many_arguments,
        reason = "one field per capability handle bound to an active external turn"
    )]
    pub(crate) fn new(
        driver_id: String,
        turn_id: String,
        request_id: String,
        branch_id: String,
        timeline: Arc<Timeline>,
        approval: Arc<Approval>,
        questions: Option<Arc<Questions>>,
        progress: Arc<StateCell<ModelProgress>>,
        cancel: CancellationToken,
        driver_failed: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            driver_id,
            turn_id,
            request_id,
            branch_id,
            timeline,
            approval,
            questions,
            progress,
            cancel,
            driver_failed,
            call_event_ids: Mutex::new(CallEventIds::default()),
        }
    }
}

pub(crate) struct ExternalTurnRegistry {
    root: Ctx,
    turns: Mutex<HashMap<String, Arc<ActiveTurn>>>,
}

impl ExternalTurnRegistry {
    pub(crate) fn new(root: Ctx) -> Self {
        Self {
            root,
            turns: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn root(&self) -> &Ctx {
        &self.root
    }
    pub(crate) fn register(&self, turn: Arc<ActiveTurn>) {
        self.turns
            .lock()
            .unwrap()
            .insert(turn.turn_id.clone(), turn);
    }

    pub(crate) fn unregister(&self, turn_id: &str) -> Option<Arc<ActiveTurn>> {
        self.turns.lock().unwrap().remove(turn_id)
    }

    pub(crate) fn active(&self, turn_id: &str) -> Option<Arc<ActiveTurn>> {
        let turn = self.turns.lock().unwrap().get(turn_id).cloned()?;
        (!turn.cancel.is_cancelled()).then_some(turn)
    }

    pub(crate) fn fail_driver(&self, driver_id: &str, reason: &str) {
        let affected: Vec<Arc<ActiveTurn>> = {
            let mut turns = self.turns.lock().unwrap();
            let matching: Vec<String> = turns
                .iter()
                .filter(|(_, turn)| turn.driver_id == driver_id)
                .map(|(id, _)| id.clone())
                .collect();
            matching
                .into_iter()
                .filter_map(|id| turns.remove(&id))
                .collect()
        };
        for turn in affected {
            {
                let mut failed = turn.driver_failed.lock().unwrap();
                if failed.is_none() {
                    *failed = Some(reason.to_owned());
                }
            }
            turn.cancel.cancel();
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
        let Some(turn) = self.0.active(&request.turn_id) else {
            return Ok(EmitProgressReply {});
        };
        if request.delta.is_empty() {
            return Ok(EmitProgressReply {});
        }
        let mut progress = turn.progress.get();
        progress.turn_id = Some(turn.turn_id.clone());
        progress.request_id = Some(turn.request_id.clone());
        match request.kind {
            ProgressKind::Text => {
                if progress.text_part_id.as_deref() != Some(request.part_id.as_str()) {
                    progress.text_part_id = Some(request.part_id);
                    progress.text.clear();
                    progress.text_offset = 0;
                }
                progress.text.push_str(&request.delta);
            }
            ProgressKind::Thinking => {
                if progress.thinking_part_id.as_deref() != Some(request.part_id.as_str()) {
                    progress.thinking_part_id = Some(request.part_id);
                    progress.thinking_started_at = Some(dim_agent_runtime::core::unix_millis());
                    progress.thinking.clear();
                    progress.thinking_offset = 0;
                }
                progress.thinking.push_str(&request.delta);
            }
            ProgressKind::ToolOutput => {
                let call_id = request.call_id.unwrap_or(request.part_id);
                if let Some(existing) = progress
                    .tools
                    .iter_mut()
                    .find(|tool| tool.call_id == call_id)
                {
                    existing.arguments.push_str(&request.delta);
                } else {
                    progress.tools.push(ToolProgress {
                        call_id,
                        name: String::new(),
                        arguments: request.delta,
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
        let turn = self
            .0
            .active(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
        if request.events.is_empty() {
            return Ok(CommitBatchReply {});
        }
        validate_step_facts(&request.events)?;
        let (drafts, new_call_ids, new_last) = {
            let known = turn.call_event_ids.lock().unwrap();
            let mut local_ids: HashMap<String, String> = HashMap::new();
            let mut local_last = known.last.clone();
            let mut drafts = Vec::with_capacity(request.events.len());
            for fact in request.events {
                match fact {
                    ExternalStepFact::Thinking { delta } => {
                        drafts.push(EventDraft::from(EventKind::Thinking(ThinkingData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            delta,
                        })));
                    }
                    ExternalStepFact::Text { delta } => {
                        drafts.push(EventDraft::from(EventKind::Text(TextData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            delta,
                        })));
                    }
                    ExternalStepFact::ToolUseStart { call_id, name } => {
                        drafts.push(EventDraft::from(EventKind::ToolUseStart(
                            ToolUseStartData {
                                turn_id: turn.turn_id.clone(),
                                request_id: turn.request_id.clone(),
                                call_id,
                                name,
                            },
                        )));
                    }
                    ExternalStepFact::ToolCall { calls } => {
                        let event_id = uuid::Uuid::now_v7().to_string();
                        for call in &calls {
                            local_ids.insert(call.id.clone(), event_id.clone());
                        }
                        local_last = Some(event_id.clone());
                        drafts.push(
                            EventDraft::from(EventKind::ToolCall(ToolCallData {
                                turn_id: turn.turn_id.clone(),
                                request_id: turn.request_id.clone(),
                                calls,
                            }))
                            .with_id(event_id),
                        );
                    }
                    ExternalStepFact::ToolCompleted { call_id, result } => {
                        let call_event_id = local_ids
                            .get(&call_id)
                            .or_else(|| known.by_call_id.get(&call_id))
                            .or(local_last.as_ref())
                            .cloned()
                            .unwrap_or_else(|| call_id.clone());
                        drafts.push(EventDraft::from(EventKind::ToolCompleted(
                            ToolCompletedData {
                                turn_id: turn.turn_id.clone(),
                                request_id: turn.request_id.clone(),
                                call_id,
                                result,
                                call_event_id,
                            },
                        )));
                    }
                    ExternalStepFact::ToolResult { results } => {
                        let call_event_id = results
                            .iter()
                            .find_map(|item| {
                                local_ids
                                    .get(&item.call_id)
                                    .or_else(|| known.by_call_id.get(&item.call_id))
                                    .cloned()
                            })
                            .or_else(|| local_last.clone());
                        let mapped = results
                            .into_iter()
                            .map(|item| ToolCallResult {
                                call_id: item.call_id,
                                result: item.result,
                            })
                            .collect();
                        drafts.push(EventDraft::from(EventKind::ToolResult(ToolResultData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            call_event_id,
                            results: mapped,
                        })));
                    }
                    ExternalStepFact::ModelUsage { usage } => {
                        drafts.push(EventDraft::from(EventKind::ModelUsage(ModelUsageData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            usage,
                        })));
                    }
                }
            }
            (drafts, local_ids, local_last)
        };
        if turn.cancel.is_cancelled() {
            return Err(turn_inactive(&request.turn_id));
        }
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
        if !new_call_ids.is_empty() || new_last.is_some() {
            let mut known = turn.call_event_ids.lock().unwrap();
            known.by_call_id.extend(new_call_ids);
            if new_last.is_some() {
                known.last = new_last;
            }
        }
        Ok(CommitBatchReply {})
    }

    pub async fn request_approval(
        &self,
        request: RequestApprovalRequest,
    ) -> Result<RequestApprovalReply, ExternalAgentError> {
        let turn = self
            .0
            .active(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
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
        let cancel = turn.cancel.child_token();
        let prompt = PromptRequest {
            call: request.call,
            source: BranchSource::Tool {
                turn_id: turn.turn_id.clone(),
                request_id: turn.request_id.clone(),
                call_id: uuid::Uuid::new_v4().to_string(),
            },
            reason: request.reason,
            risk: None,
            env: request.env,
        };
        match turn.approval.prompt(prompt, cancelled_on(&cancel)).await {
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
        let turn = self
            .0
            .active(&request.turn_id)
            .ok_or_else(|| turn_inactive(&request.turn_id))?;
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
        let waiter = register_interactive_question(
            &questions,
            AskQuestionsRequest {
                branch_id: turn.branch_id.clone(),
                request_id: turn.request_id.clone(),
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
            AskQuestionsError::Cancelled { message } | AskQuestionsError::Closed { message } => {
                ExternalAgentError::TurnInactive { message }
            }
        })?;
        let call_event_id = uuid::Uuid::now_v7().to_string();
        let event = turn
            .timeline
            .append(
                EventDraft::from(EventKind::ToolCall(ToolCallData {
                    turn_id: turn.turn_id.clone(),
                    request_id: turn.request_id.clone(),
                    calls: vec![ToolCall {
                        id: call_id.clone(),
                        name: "ask_user".into(),
                        input,
                    }],
                }))
                .with_id(call_event_id.clone()),
            )
            .map_err(|error| match error {
                AgentError::Closed(_) | AgentError::Cancelled(_) | AgentError::BranchEnded(_) => {
                    turn_inactive(&request.turn_id)
                }
                other => ExternalAgentError::ProcessFailed {
                    message: other.to_string(),
                },
            })?;
        let cancel = turn.cancel.child_token();
        let published = tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            result = turn.timeline.published(event.sequence) => result.is_ok(),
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
                    ..ToolResult::text(reply.result_text)
                };
                let _ =
                    turn.timeline
                        .append(EventDraft::from(EventKind::ToolResult(ToolResultData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            call_event_id: Some(call_event_id),
                            results: vec![ToolCallResult {
                                call_id,
                                result: tool_result,
                            }],
                        })));
                Ok(RequestQuestionReply {
                    answers: reply.answers,
                    declined: reply.declined,
                })
            }
            Err(error) => {
                let _ =
                    turn.timeline
                        .append(EventDraft::from(EventKind::ToolResult(ToolResultData {
                            turn_id: turn.turn_id.clone(),
                            request_id: turn.request_id.clone(),
                            call_event_id: Some(call_event_id),
                            results: vec![ToolCallResult {
                                call_id,
                                result: ToolResult::error(error.to_string()),
                            }],
                        })));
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

fn turn_inactive(turn_id: &str) -> ExternalAgentError {
    ExternalAgentError::TurnInactive {
        message: format!("turn `{turn_id}` is not active"),
    }
}

fn validate_step_facts(facts: &[ExternalStepFact]) -> Result<(), ExternalAgentError> {
    for fact in facts {
        match fact {
            ExternalStepFact::ToolUseStart { call_id, name } => {
                if call_id.trim().is_empty() || name.trim().is_empty() {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_use_start requires non-empty callId and name".into(),
                    });
                }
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
            }
            ExternalStepFact::ToolCompleted { call_id, .. } => {
                if call_id.trim().is_empty() {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_completed requires non-empty callId".into(),
                    });
                }
            }
            ExternalStepFact::ToolResult { results } => {
                if results.is_empty() || results.iter().any(|item| item.call_id.trim().is_empty()) {
                    return Err(ExternalAgentError::InvalidInput {
                        message: "tool_result requires non-empty results with callId".into(),
                    });
                }
            }
            ExternalStepFact::Thinking { .. }
            | ExternalStepFact::Text { .. }
            | ExternalStepFact::ModelUsage { .. } => {}
        }
    }
    Ok(())
}

pub(crate) struct ExternalTurnSinkPlugin {
    root: Ctx,
    registry: Key<ExternalTurnRegistry>,
    sink: Key<ExternalTurnSink>,
}

impl ExternalTurnSinkPlugin {
    pub(crate) fn new(names: &Names<'_>, root: Ctx) -> rutis::Result<Self> {
        Ok(Self {
            root,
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
        let root = self.root.clone();
        Box::pin(async move {
            let registry = Arc::new(ExternalTurnRegistry::new(root));
            let sink = Arc::new(ExternalTurnSink(registry.clone()));
            ctx.provide_at(self.registry.clone(), registry)?;
            ctx.provide_at(self.sink.clone(), sink)?;
            Ok(Effect::Done)
        })
    }
}
