use super::*;
use crate::{interaction::Approval, projection::tool_id};
use dim_agent_types::{
    ApprovalDecision, CompactionTrigger, ContentBlock, ContextCompactionResult, ExecStatus, markup,
};
use std::collections::BTreeSet;
use v2::{SessionUpdate as Update, StopReason as Reason, ToolCallStatus as Status};

pub(in crate::gateway) enum InteractionChange<'a> {
    Refresh,
    Event(&'a EventContent),
    Resumed,
}

enum ToolActivity {
    Runnable,
    AwaitingPermission,
}

#[derive(Default)]
pub(super) struct Activity {
    interrupted: bool,
    pub(super) echoed: HashSet<String>,
    pub(super) compacting: HashMap<u64, CompactionTrigger>,
    background: BTreeSet<String>,
    tools: HashMap<String, ToolActivity>,
    requires_action: bool,
    model: LastModel,
    deferred: Option<Reason>,
    ended_through: u64,
}

impl Activity {
    pub(super) fn disconnected(&mut self) {
        for tool in self.tools.values_mut() {
            *tool = ToolActivity::Runnable;
        }
    }

    fn finish_compaction(&mut self, start: Option<u64>) -> bool {
        start.is_some_and(|start| self.compacting.remove(&start).is_some())
    }
}

fn text(value: String) -> Block {
    Block::Text(v2::TextContent::new(value))
}

fn chunk(id: String, delta: String, thought: bool) -> Option<Update> {
    if delta.is_empty() {
        return None;
    }
    Some(if thought {
        Update::AgentThoughtChunk(v2::ContentChunk::new(text(delta), format!("thought:{id}")))
    } else {
        Update::AgentMessageChunk(v2::ContentChunk::new(text(delta), id))
    })
}

pub(super) fn failure(message: &str, auth: bool) -> Reason {
    let error = v2::Error::new(if auth { -32000 } else { -32603 }, message)
        .data(json!({"code":"turn_failed"}));
    Reason::Error(v2::ErrorStopReason::new().error(error))
}

fn external(user: UserInput) -> Vec<Block> {
    user.content
        .into_iter()
        .enumerate()
        .filter_map(|(index, part)| match part {
            ContentBlock::Text { text: value } if markup::runtime_context(index, &value) => None,
            ContentBlock::Text { text: value } | ContentBlock::Attachment { text: value, .. } => {
                Some(text(value))
            }
            ContentBlock::Image { source } => source
                .data
                .map(|data| Block::Image(v2::ImageContent::new(data, source.media_type))),
        })
        .collect()
}

fn started(id: String, title: String) -> Update {
    Update::ToolCallUpdate(
        v2::ToolCallUpdate::new(id)
            .title(title)
            .kind(v2::ToolKind::Execute)
            .status(Status::InProgress),
    )
}

impl Gateway {
    pub(in crate::gateway) fn interaction_state(&mut self, id: &str) -> Result<(), Error> {
        if self.protocol == ProtocolVersion::V2
            && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
            && let Some(update) =
                s.interaction_update(id, &self.interactions, InteractionChange::Refresh)
        {
            self.update_v2(id, update)?;
        }
        Ok(())
    }
}

impl State {
    pub(in crate::gateway) fn track_tools(
        &mut self,
        branch: &str,
        turn: Option<&str>,
        event: &EventContent,
    ) {
        let Some(turn) = turn else { return };
        let tools = &mut self.activity.tools;
        match event {
            EventContent::ToolCall(batch) if batch.turn_id == turn => {
                for call in &batch.calls {
                    if call.name != dim_client::question::TOOL {
                        tools.insert(
                            tool_id(branch, &batch.request_id, &call.id),
                            ToolActivity::Runnable,
                        );
                    }
                }
            }
            EventContent::ToolCompleted(d) if d.turn_id == turn => {
                tools.remove(&tool_id(branch, &d.request_id, &d.call_id));
            }
            EventContent::ToolResult(d) if d.turn_id == turn => {
                for result in &d.results {
                    tools.remove(&tool_id(branch, &d.request_id, &result.call_id));
                }
            }
            _ => {}
        }
    }
}

impl Session {
    pub(in crate::gateway) fn interaction_update(
        &mut self,
        id: &str,
        interactions: &HashMap<String, Interaction>,
        change: InteractionChange<'_>,
    ) -> Option<Update> {
        let turn = self.projection.turn.as_ref()?;
        let branch = &self.projection.branch;
        if self.removing || self.cancelling_turn().is_some() {
            return None;
        }
        let resumed = match change {
            InteractionChange::Refresh => false,
            InteractionChange::Resumed => true,
            InteractionChange::Event(event) => match event {
                EventContent::ToolResult(data) => &data.turn_id == turn,
                EventContent::ModelStart(data) => &data.turn_id == turn,
                EventContent::Text(data) | EventContent::Thinking(data) => &data.turn_id == turn,
                _ => false,
            },
        };
        if self.recovery.is_some() {
            return if resumed {
                self.waiting_v2(false)
            } else {
                None
            };
        }
        if !self.v2.commands.is_empty()
            || !self.v2.activity.compacting.is_empty()
            || self
                .v2
                .activity
                .tools
                .values()
                .any(|tool| matches!(tool, ToolActivity::Runnable))
        {
            return self.waiting_v2(false);
        }
        let question = self.config.methods.contains("session.question.respond")
            && self.questions.calls().any(|call| call.branch_id == *branch);
        let permission = interactions.values().any(|request| {
            request
                .approval
                .as_ref()
                .is_some_and(|approval| approval.source.is_some())
                && request.foreground(id, branch, turn)
        });
        let waiting = question || permission;
        if waiting || resumed {
            self.waiting_v2(waiting)
        } else {
            None
        }
    }

    pub(super) fn waiting_v2(&mut self, waiting: bool) -> Option<Update> {
        if self.v2.activity.requires_action == waiting {
            return None;
        }
        self.v2.activity.requires_action = waiting;
        self.snapshot(None)
    }

    fn permission_call(&self, approval: &Approval) -> Option<String> {
        let (turn, id) = approval.source_tool()?;
        (self.projection.turn.as_deref() == Some(turn)
            && self.projection.branch == approval.branch_id)
            .then_some(id)
    }

    pub(in crate::gateway) fn awaiting_permission(&mut self, approval: &Approval) {
        if let Some(id) = self.permission_call(approval)
            && let Some(tool) = self.v2.activity.tools.get_mut(&id)
        {
            *tool = ToolActivity::AwaitingPermission;
        }
    }

    pub(in crate::gateway) fn permission_ended(
        &mut self,
        approval: &Approval,
        decision: Option<ApprovalDecision>,
        interactions: &HashMap<String, Interaction>,
    ) -> Option<Update> {
        let id = self.permission_call(approval)?;
        if matches!(decision, Some(ApprovalDecision::Deny)) {
            if matches!(
                self.v2.activity.tools.get(&id),
                Some(ToolActivity::AwaitingPermission)
            ) {
                self.v2.activity.tools.remove(&id);
            }
            return self.interaction_update(
                &approval.session_id,
                interactions,
                InteractionChange::Refresh,
            );
        }
        if let Some(tool) = self.v2.activity.tools.get_mut(&id) {
            *tool = ToolActivity::Runnable;
        }
        if self.removing || self.cancelling_turn().is_some() {
            return None;
        }
        self.waiting_v2(false)
    }

    pub(super) fn settle_v2(&mut self, reason: Reason) -> Option<Update> {
        let reason = match (self.v2.activity.deferred.take(), reason) {
            (Some(previous @ Reason::Error(_)), _) => previous,
            (_, error @ Reason::Error(_)) => error,
            (Some(Reason::Cancelled), _) | (_, Reason::Cancelled) => Reason::Cancelled,
            (Some(Reason::MaxTokens), Reason::EndTurn) => Reason::MaxTokens,
            (_, reason) => reason,
        };
        if self.active_v2() {
            self.v2.activity.deferred = Some(reason);
            None
        } else {
            self.snapshot(Some(reason))
        }
    }

    pub(in crate::gateway) fn end_v2(
        &mut self,
        sequence: u64,
        id: &str,
        outcome: &TurnOutcome,
    ) -> Vec<Update> {
        if sequence <= self.v2.activity.ended_through {
            return Vec::new();
        }
        self.v2.activity.ended_through = sequence;
        self.v2.activity.tools.clear();
        self.v2.activity.requires_action = false;
        let cancelled = std::mem::take(&mut self.v2.activity.interrupted)
            && self.projection.turn.as_deref() == Some(id);
        let mut updates = Vec::new();
        if !self.active_v2() {
            self.projection.turn = Some(id.into());
            updates.extend(self.snapshot(None));
        }
        self.projection.turn = None;
        let reason = match outcome {
            TurnOutcome::Completed { reason } if reason == "output_limit" => Reason::MaxTokens,
            TurnOutcome::Completed { .. } => Reason::EndTurn,
            TurnOutcome::Cancelled { .. } => Reason::Cancelled,
            TurnOutcome::Failed { .. } if cancelled => Reason::Cancelled,
            TurnOutcome::Failed { error } => failure(
                error,
                self.v2.activity.model.failure(id, outcome) == Some(FailureReason::AuthRejected),
            ),
        };
        updates.extend(self.settle_v2(reason));
        updates
    }

    pub(in crate::gateway) fn replay_from(&self) -> (u64, HashSet<u64>) {
        (
            self.projection.through,
            self.v2.activity.compacting.keys().copied().collect(),
        )
    }
    pub(in crate::gateway) fn retire_compactions(
        &mut self,
        starts: HashSet<u64>,
    ) -> Option<Update> {
        if starts.is_empty() {
            return None;
        }
        self.v2
            .activity
            .compacting
            .retain(|start, _| !starts.contains(start));
        self.settle_v2(Reason::Cancelled)
    }

    pub(in crate::gateway) fn sync_v2(
        &mut self,
        tasks: &[dim_agent_types::PendingExec],
        turn: Option<String>,
        moved: bool,
    ) -> Vec<Update> {
        let active = self.active_v2();
        if self.projection.turn != turn {
            self.v2.activity.tools.clear();
            self.v2.activity.requires_action = false;
            self.v2.activity.interrupted = false;
            self.projection.turn = turn;
        }
        let mut updates = Vec::new();
        let mut current = BTreeSet::new();
        for task in tasks {
            let id = json!(["background", task.task_id]).to_string();
            if !self.v2.activity.background.contains(&id) {
                updates.push(started(id.clone(), task.description.clone()));
            }
            current.insert(id);
        }
        if moved || self.v2.activity.background != current || active != self.active_v2() {
            self.v2.activity.background = current;
            if active && !self.active_v2() {
                let reason = self.v2.activity.deferred.take();
                updates.extend(self.snapshot(reason));
            } else {
                updates.extend(self.snapshot(None));
            }
        }
        updates
    }
    pub(in crate::gateway) fn switch_v2(&mut self) -> Option<Update> {
        let running =
            self.projection.turn.take().is_some() || !self.v2.activity.compacting.is_empty();
        let previous = std::mem::take(&mut self.v2.activity);
        if previous.interrupted {
            return self.settle_v2(Reason::Cancelled);
        }
        if running {
            return self.settle_v2(failure(
                "The default branch changed. Work is still running on the previous branch.",
                false,
            ));
        }
        None
    }
    pub(in crate::gateway) fn progress_v2(&mut self, progress: Progress) -> Option<Update> {
        let (id, delta) = self.projection.progress_text(progress)?;
        chunk(id, delta, false)
    }
    pub(super) fn active_v2(&self) -> bool {
        self.projection.turn.is_some()
            || !self.v2.activity.compacting.is_empty()
            || !self.v2.commands.is_empty()
    }
    pub(super) fn snapshot(&mut self, reason: Option<Reason>) -> Option<Update> {
        let running = self.active_v2();
        if let Some(reported) = &mut self.v2.running_at_close {
            if running || !*reported {
                return None;
            }
            *reported = false;
        }
        let background: Vec<_> = self
            .v2
            .activity
            .background
            .iter()
            .map(|id| v2::BackgroundWork::ToolCall(v2::BackgroundToolCall::new(id.clone())))
            .collect();
        Some(Update::StateUpdate(
            if running && self.v2.activity.requires_action {
                v2::StateUpdate::RequiresAction(
                    v2::RequiresActionStateUpdate::new().background(background),
                )
            } else if running {
                v2::StateUpdate::Running(v2::RunningStateUpdate::new().background(background))
            } else {
                v2::StateUpdate::Idle(
                    v2::IdleStateUpdate::new()
                        .stop_reason(reason)
                        .background(background),
                )
            },
        ))
    }
    pub(in crate::gateway) fn project_v2(&mut self, event: &Event) -> Vec<Update> {
        let active = self.active_v2();
        let mut updates = Vec::new();
        let mut settled = None;
        let projection = &mut self.projection;
        self.v2.track_tools(
            &projection.branch,
            projection.turn.as_deref(),
            &event.content,
        );
        let activity = &mut self.v2.activity;
        activity.model.event(&event.content, None);
        match &event.content {
            EventContent::Input(d) => {
                if let Some(user) = &d.user {
                    projection.inputs.insert(event.id.clone(), user.clone());
                }
            }
            EventContent::InputDeleted(d) => {
                projection.inputs.remove(&d.input_id);
            }
            EventContent::InputApplied(d) => {
                let user = projection.inputs.remove(&d.input_id);
                if activity.echoed.remove(&d.input_id) {
                    return updates;
                }
                let blocks = self
                    .v2
                    .pending
                    .iter()
                    .find(|p| {
                        p.input.as_ref().is_some_and(|input| {
                            input.id == d.input_id && input.origin != Origin::Replacement
                        })
                    })
                    .map(|p| p.blocks.clone())
                    .or_else(|| user.map(external));
                if let Some(content) = blocks.filter(|b| !b.is_empty()) {
                    updates.push(Update::UserMessage(
                        v2::UserMessage::new(d.input_id.clone()).content(content),
                    ));
                }
            }
            EventContent::Text(d) => updates.extend(chunk(
                d.request_id.clone(),
                projection.committed_text(&d.request_id, &d.delta, false),
                false,
            )),
            EventContent::Thinking(d) => updates.extend(chunk(
                d.request_id.clone(),
                projection.committed_text(&d.request_id, &d.delta, true),
                true,
            )),
            EventContent::ModelEnd(d) => projection.close_output(d.request_id.clone()),
            EventContent::TurnStart(d) => {
                if projection.turn.as_ref() != Some(&d.turn_id) {
                    activity.tools.clear();
                    activity.requires_action = false;
                }
                activity.interrupted = false;
                projection.turn = Some(d.turn_id.clone());
            }
            EventContent::StopInterrupt if projection.turn.is_some() => {
                activity.interrupted = true;
            }
            EventContent::TurnEnd(d) => {
                return self.end_v2(event.sequence, &d.turn_id, &d.outcome);
            }
            EventContent::CompactionStart(data) => {
                if data.trigger == CompactionTrigger::Manual
                    && let Some(local) = self.v2.commands.front()
                    && let Some(stop) = self.v2.stops.iter_mut().find(|stop| {
                        stop.branch == projection.branch
                            && stop.target == StopTarget::Command(local.token)
                    })
                {
                    stop.target = StopTarget::Manual(event.sequence);
                }
                activity.compacting.insert(event.sequence, data.trigger);
            }
            EventContent::Compaction(d) => {
                if !activity.finish_compaction(d.start) {
                    return updates;
                }
                settled = Some(match &d.outcome {
                    ContextCompactionResult::Cancelled { .. } => Reason::Cancelled,
                    ContextCompactionResult::Failed { error, .. } => failure(error, false),
                    _ => Reason::EndTurn,
                });
            }
            EventContent::CompactionSummary(d) if activity.finish_compaction(d.start) => {
                settled = Some(Reason::EndTurn);
            }
            EventContent::ExecStarted(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity.background.insert(id.clone()) {
                    updates.push(started(id, d.description.clone()));
                    updates.extend(self.snapshot(None));
                }
            }
            EventContent::ExecEnded(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity.background.remove(&id) {
                    let status = match d.status {
                        ExecStatus::Completed => Status::Completed,
                        ExecStatus::Failed => Status::Failed,
                        ExecStatus::Cancelled => Status::Cancelled,
                    };
                    let content =
                        v2::Content::new(text(crate::projection::preview(&d.result.content)));
                    updates.push(Update::ToolCallUpdate(
                        v2::ToolCallUpdate::new(id)
                            .status(status)
                            .content(vec![v2::ToolCallContent::Content(Box::new(content))]),
                    ));
                    updates.extend(self.snapshot(None));
                }
            }
            _ => {}
        }
        if let Some(reason) = settled {
            updates.extend(self.settle_v2(reason));
        } else if !active && self.active_v2() {
            updates.extend(self.snapshot(None));
        }
        updates
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page<'a> {
    #[serde(flatten)]
    target: Target<'a>,
    after: u64,
    through: u64,
}
pub(in crate::gateway) async fn recover_gap(
    rpc: &Rpc,
    session_id: &str,
    prepared: &mut Prepared,
    (mut after, mut outstanding): (u64, HashSet<u64>),
    same_instance: bool,
) -> Result<HashSet<u64>, Error> {
    let child = prepared.history.last_mut().expect("a history window");
    let start = |event: &Event| match &event.content {
        EventContent::Compaction(end) => end.start,
        EventContent::CompactionSummary(end) => end.start,
        _ => None,
    };
    for sequence in child.events.iter().filter_map(start) {
        outstanding.remove(&sequence);
    }
    let original = child.events.len();
    let gap = child
        .events
        .first()
        .map_or(prepared.through, |e| e.sequence.saturating_sub(1));
    let through = if prepared.turn.is_some()
        && DisplayMode::negotiate(|feature| rpc.supports(feature)).is_transcript()
    {
        prepared.through
    } else {
        child
            .events
            .iter()
            .rev()
            .take_while(|event| event.sequence > after)
            .find(|event| {
                matches!(&event.content, EventContent::TurnEnd(end)
                if matches!(end.outcome, TurnOutcome::Failed { .. }))
            })
            .map_or(gap, |event| event.sequence)
    };
    let turn = prepared.turn.as_ref().map(|turn| &turn.turn_id);
    while after < through {
        let query = Page {
            target: Target {
                session_id,
                branch_id: &prepared.branch,
            },
            after,
            through,
        };
        let page: dim_client::wire::History =
            rpc.typed("session.history", encode_native(query)?).await?;
        let next = page.next(after, Some(through)).map_err(cursor_error)?;
        for raw in page.events {
            let event = decode_native::<Event>(raw)?;
            let include = match &event.content {
                EventContent::StopInterrupt => true,
                _ if event.sequence > gap => false,
                EventContent::TurnStart(_) | EventContent::TurnEnd(_) => true,
                EventContent::ToolCall(data) => turn == Some(&data.turn_id),
                EventContent::ToolCompleted(data) => turn == Some(&data.turn_id),
                EventContent::ToolResult(data) => turn == Some(&data.turn_id),
                EventContent::ModelEnd(m) => matches!(m.outcome, ModelOutputOutcome::Failed { .. }),
                _ => start(&event).is_some_and(|sequence| outstanding.remove(&sequence)),
            };
            if include {
                child.events.push(event);
            }
        }
        let Some(next) = next else { break };
        after = next;
    }
    if original != child.events.len() {
        child.events.sort_by_key(|event| event.sequence);
        child.events.dedup_by_key(|event| event.sequence);
    }
    if same_instance {
        outstanding.clear();
    }
    Ok(outstanding)
}
