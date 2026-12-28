use super::*;
use crate::{interaction::Approval, projection::tool_id};
use dim_agent_types::{
    ApprovalDecision, CompactionTrigger, ContentBlock, ContextCompactionResult, ExecStatus, markup,
};
use std::collections::BTreeMap;
use v2::{SessionUpdate as Update, StopReason as Reason, ToolCallStatus as Status};

pub(in crate::gateway) enum InteractionChange<'a> {
    Refresh,
    Snapshot,
    Event(&'a EventContent),
    Resumed,
}

#[derive(Default)]
pub(in crate::gateway) struct Activity {
    pub(in crate::gateway) reported: bool,
    pub(in crate::gateway) config_through: u64,
    interrupted: bool,
    pub(super) pending_manual: Option<u64>,
    manual_resolved_through: u64,
    pub(in crate::gateway) manual_ended_at: u64,
    pub(super) echoed: HashSet<String>,
    pub(super) compacting: HashMap<u64, CompactionTrigger>,
    retire_through: Option<u64>,
    background: BTreeMap<String, String>,
    tools: HashSet<String>,
    requires_action: bool,
    model: LastModel,
    deferred: Option<Reason>,
    ended_through: u64,
}

impl Activity {
    pub(super) fn manual(&self) -> Option<u64> {
        self.compacting
            .iter()
            .filter_map(|(&start, trigger)| {
                (*trigger == CompactionTrigger::Manual).then_some(start)
            })
            .max()
    }

    pub(in crate::gateway) fn mark_compactions_for_retirement(&mut self) {
        self.retire_through = self
            .compacting
            .keys()
            .copied()
            .chain(self.pending_manual)
            .max();
    }

    fn resolve_manual(&mut self, command: Option<u64>) {
        if let Some(command) = command {
            self.manual_resolved_through = self.manual_resolved_through.max(command);
            self.pending_manual = self
                .pending_manual
                .filter(|&id| id > self.manual_resolved_through);
        }
    }

    pub(in crate::gateway) fn merge_manual(&mut self, previous: &Self) {
        self.pending_manual = self.pending_manual.max(previous.pending_manual);
        self.resolve_manual(Some(previous.manual_resolved_through));
    }
}

impl Session {
    fn finish_compaction(
        &mut self,
        sequence: u64,
        start: Option<u64>,
        command: Option<u64>,
    ) -> bool {
        let activity = &mut self.v2.activity;
        let trigger = start.and_then(|id| activity.compacting.remove(&id));
        activity.resolve_manual(command);
        if command.is_some() || trigger == Some(CompactionTrigger::Manual) {
            activity.manual_ended_at = sequence;
            self.v2.discard_compaction_stop(&self.projection.branch);
        }
        trigger.is_some()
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
            ContentBlock::Image { source } if source.url.is_some() => source
                .url
                .map(|url| Block::ResourceLink(v2::ResourceLink::new(source.media_type, url))),
            ContentBlock::Image { source } => Some(match source.data {
                Some(data) => Block::Image(v2::ImageContent::new(data, source.media_type)),
                None => text("[Loading image…]".into()),
            }),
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
            s.send_update(&self.cx, &self.outbox, id, update)?;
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
                        tools.insert(tool_id(branch, &batch.request_id, &call.id));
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
        if self.removal.is_some() || self.cancelling_turn().is_some() {
            return None;
        }
        let resumed = match change {
            InteractionChange::Refresh | InteractionChange::Snapshot => false,
            InteractionChange::Resumed => true,
            InteractionChange::Event(event) => match event {
                EventContent::ToolResult(data) => &data.turn_id == turn,
                EventContent::ModelStart(data) => &data.turn_id == turn,
                EventContent::Text(data) | EventContent::Thinking(data) => &data.turn_id == turn,
                _ => false,
            },
        };
        if !matches!(change, InteractionChange::Snapshot)
            && (self.v2.switching.is_some() || self.config_delivery != resume::ConfigDelivery::Live)
        {
            return if resumed {
                self.waiting_v2(false)
            } else {
                None
            };
        }
        let permissions: HashSet<_> = interactions
            .values()
            .filter(|request| request.session == id)
            .filter_map(|request| self.permission_call(request.approval.as_ref()?))
            .collect();
        if !self.v2.commands.is_empty()
            || !self.v2.activity.compacting.is_empty()
            || !self.v2.activity.tools.is_subset(&permissions)
        {
            return self.waiting_v2(false);
        }
        let question = self.config.methods.contains("session.question.respond")
            && self.questions.calls().any(|call| call.branch_id == *branch);
        let waiting = question || !permissions.is_empty();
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

    pub(in crate::gateway) fn permission_ended(
        &mut self,
        approval: &Approval,
        decision: Option<ApprovalDecision>,
        interactions: &HashMap<String, Interaction>,
    ) -> Option<Update> {
        let id = self.permission_call(approval)?;
        if matches!(decision, Some(ApprovalDecision::Deny)) {
            self.v2.activity.tools.remove(&id);
            return self.interaction_update(
                &approval.session_id,
                interactions,
                InteractionChange::Refresh,
            );
        }
        if self.removal.is_some() || self.cancelling_turn().is_some() {
            return None;
        }
        self.waiting_v2(false)
    }
}

fn image_input(event: &Event) -> Option<&str> {
    match &event.content {
        EventContent::InputApplied(d) => Some(&d.input_id),
        EventContent::InputConsumed(d) => Some(&d.input_id),
        _ => None,
    }
}

fn stored_image(block: &ContentBlock) -> bool {
    matches!(block,ContentBlock::Image {source} if source.data.is_none() && source.url.is_none())
}

async fn load_images(rpc: &Rpc, id: &str, user: &mut UserInput, replay: bool) -> Result<(), Error> {
    for block in &mut user.content {
        if !stored_image(block) {
            continue;
        }
        let ContentBlock::Image { source } = block else {
            unreachable!()
        };
        let data = match source.file_id.as_deref() {
            Some(file) => image_data(rpc, id, file).await,
            None => Err(Error::internal_error()),
        };
        match data {
            Ok(data) => source.data = Some(data),
            Err(e) if replay => return Err(e),
            Err(_) => {
                *block = ContentBlock::Text {
                    text: UNAVAILABLE_IMAGE.into(),
                }
            }
        }
    }
    Ok(())
}

pub(in crate::gateway) async fn loaded_message(
    rpc: &Rpc,
    id: &str,
    input: String,
    mut user: UserInput,
) -> Update {
    let _ = load_images(rpc, id, &mut user, false).await;
    Update::UserMessage(v2::UserMessage::new(input).content(external(user)))
}

impl Session {
    pub(in crate::gateway) fn live_image(&self, event: &Event) -> Option<(String, UserInput)> {
        let input = image_input(event)?;
        let user = self.projection.inputs.get(input)?;
        if self.v2.activity.echoed.contains(input)
            || self.v2.pending.iter().any(|p| {
                p.input
                    .as_ref()
                    .is_some_and(|i| i.id == input && i.origin != Origin::Replacement)
            })
        {
            return None;
        }
        user.content
            .iter()
            .any(stored_image)
            .then(|| (input.to_owned(), user.clone()))
    }

    pub(in crate::gateway) async fn hydrate_v2(
        &mut self,
        rpc: &Rpc,
        id: &str,
        event: &Event,
    ) -> Result<(), Error> {
        if let Some(input) = image_input(event)
            && let Some(user) = self.projection.inputs.get_mut(input)
        {
            load_images(rpc, id, user, true).await?;
        }
        Ok(())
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

    pub(in crate::gateway) fn retire_compactions(&mut self) -> Option<Update> {
        let activity = &mut self.v2.activity;
        let through = activity.retire_through.take()?;
        activity.resolve_manual(Some(through));
        let retired: Vec<_> = activity
            .compacting
            .keys()
            .copied()
            .filter(|&start| start <= through)
            .collect();
        if retired.is_empty() {
            return None;
        }
        for start in retired {
            activity.compacting.remove(&start);
        }
        if !activity.compacting.is_empty() {
            return None;
        }
        self.settle_v2(Reason::Cancelled)
    }

    pub(in crate::gateway) fn sync_v2(
        &mut self,
        tasks: &[dim_agent_types::PendingExec],
        turn: Option<String>,
    ) -> Vec<Update> {
        let active = self.active_v2();
        if self.projection.turn != turn {
            self.v2.activity.tools.clear();
            self.v2.activity.requires_action = false;
            self.v2.activity.interrupted = false;
            self.projection.turn = turn;
        }
        let mut updates = Vec::new();
        let mut current = BTreeMap::new();
        for task in tasks {
            let id = json!(["background", task.task_id]).to_string();
            if !self.v2.activity.background.contains_key(&id) {
                updates.push(started(id.clone(), task.description.clone()));
            }
            current.insert(id, task.description.clone());
        }
        if self.v2.activity.background != current || active != self.active_v2() {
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
    pub(in crate::gateway) fn active_v2(&self) -> bool {
        self.projection.turn.is_some()
            || !self.v2.activity.compacting.is_empty()
            || !self.v2.commands.is_empty()
    }
    pub(in crate::gateway) fn current_background(&self) -> Vec<Update> {
        self.v2
            .activity
            .background
            .iter()
            .map(|(id, title)| started(id.clone(), title.clone()))
            .collect()
    }
    fn background_changed(&mut self) -> Option<Update> {
        if self.v2.close_report == Some(CloseReport::Idle) {
            self.v2.close_report = Some(CloseReport::BackgroundChanged);
        }
        self.snapshot(None)
    }
    pub(in crate::gateway) fn snapshot(&mut self, reason: Option<Reason>) -> Option<Update> {
        let running = self.active_v2();
        if let Some(reported) = &mut self.v2.close_report {
            if running || *reported != CloseReport::Running {
                return None;
            }
            *reported = CloseReport::Idle;
        }
        let background: Vec<_> = self
            .v2
            .activity
            .background
            .keys()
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
    pub(in crate::gateway) fn leave_ancestor(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.v2.activity)
            .background
            .into_keys()
            .map(|id| Update::ToolCallUpdate(v2::ToolCallUpdate::new(id).status(Status::Cancelled)))
            .collect()
    }

    pub(in crate::gateway) fn project_v2(&mut self, event: &Event) -> Vec<Update> {
        let mut updates = self.content_v2(event);
        updates.extend(self.activity_v2(event));
        updates
    }

    pub(in crate::gateway) fn content_v2(&mut self, event: &Event) -> Vec<Update> {
        let mut updates = Vec::new();
        let activity = &mut self.v2.activity;
        let projection = &mut self.projection;
        match &event.content {
            EventContent::Input(d) => {
                if let Some(user) = &d.user {
                    projection.inputs.insert(event.id.clone(), user.clone());
                }
            }
            EventContent::InputConsumed(d) => {
                if let Some(content) = projection
                    .inputs
                    .remove(&d.input_id)
                    .map(external)
                    .filter(|b| !b.is_empty())
                {
                    updates.push(Update::UserMessage(
                        v2::UserMessage::new(d.input_id.clone()).content(content),
                    ));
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
            _ => {}
        }
        updates
    }

    pub(in crate::gateway) fn activity_v2(&mut self, event: &Event) -> Vec<Update> {
        let active = self.active_v2();
        let mut updates = Vec::new();
        let mut settled = None;
        self.v2.track_tools(
            &self.projection.branch,
            self.projection.turn.as_deref(),
            &event.content,
        );
        let activity = &mut self.v2.activity;
        let projection = &mut self.projection;
        activity.model.event(&event.content, None);
        match &event.content {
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
            EventContent::Compact => activity.pending_manual = Some(event.sequence),
            EventContent::CompactionStart(data) => {
                activity.resolve_manual(data.command);
                activity.compacting.insert(event.sequence, data.trigger);
            }
            EventContent::Compaction(d) => {
                if !self.finish_compaction(event.sequence, d.start, d.command) {
                    return updates;
                }
                settled = Some(match &d.outcome {
                    ContextCompactionResult::Cancelled { .. } => Reason::Cancelled,
                    ContextCompactionResult::Failed { error, .. } => failure(error, false),
                    _ => Reason::EndTurn,
                });
            }
            EventContent::CompactionSummary(d) => {
                settled = self
                    .finish_compaction(event.sequence, d.start, None)
                    .then_some(Reason::EndTurn);
            }
            EventContent::ExecStarted(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity
                    .background
                    .insert(id.clone(), d.description.clone())
                    .is_none()
                {
                    updates.push(started(id, d.description.clone()));
                    updates.extend(self.background_changed());
                }
            }
            EventContent::ExecEnded(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity.background.remove(&id).is_some() {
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
                    updates.extend(self.background_changed());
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
