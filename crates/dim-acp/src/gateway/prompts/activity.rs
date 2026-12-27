use super::*;
use dim_agent_types::{ContentBlock, ContextCompactionResult, ExecStatus, markup};
use std::collections::BTreeSet;
use v2::{SessionUpdate as Update, StopReason as Reason, ToolCallStatus as Status};

#[derive(Default)]
pub(in crate::gateway) struct Activity {
    pub(in crate::gateway) reported: bool,
    pub(super) echoed: HashSet<String>,
    pub(super) released: HashSet<String>,
    pub(super) compacting: HashSet<u64>,
    background: BTreeSet<String>,
    model: LastModel,
    deferred: Option<Reason>,
    pub(super) recovered_ends: HashSet<String>,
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

impl State {
    pub(in crate::gateway) fn sync_inputs(
        &mut self,
        inputs: &[dim_agent_types::PendingInput],
        config: &Config,
    ) {
        if config.methods.contains("session.input.pending") {
            self.activity.released = inputs
                .iter()
                .filter(|i| i.applied)
                .map(|i| i.input_id.clone())
                .collect();
        }
    }
}

impl Session {
    pub(in crate::gateway) async fn hydrate_v2(
        &mut self,
        rpc: &Rpc,
        id: &str,
        event: &Event,
        replay: bool,
    ) -> Result<(), Error> {
        let input = match &event.content {
            EventContent::InputApplied(d) => &d.input_id,
            EventContent::InputConsumed(d) => &d.input_id,
            _ => return Ok(()),
        };
        if self.v2.pending.iter().any(|p| p.holds(input)) {
            return Ok(());
        }
        if let Some(user) = self.projection.inputs.get_mut(input) {
            for block in &mut user.content {
                if let ContentBlock::Image { source } = block
                    && source.data.is_none()
                    && source.url.is_none()
                {
                    let file = source
                        .file_id
                        .as_deref()
                        .ok_or_else(Error::internal_error)?;
                    match image_data(rpc, id, file).await {
                        Ok(data) => source.data = Some(data),
                        Err(e) if !replay && stored_file_unreadable(&e) => {
                            *block = ContentBlock::Text {
                                text: UNAVAILABLE_IMAGE.into(),
                            };
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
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
            Some(self.snapshot(Some(reason)))
        }
    }

    pub(in crate::gateway) fn end_v2(&mut self, id: &str, outcome: &TurnOutcome) -> Option<Update> {
        if self.projection.turn.as_deref() != Some(id) {
            return None;
        }
        self.projection.turn = None;
        if self.v2.pending.iter().any(|p| p.recovering()) {
            self.v2.activity.recovered_ends.insert(id.to_owned());
        }
        let reason = self.turn_reason(id, outcome);
        self.settle_v2(reason)
    }

    fn turn_reason(&self, id: &str, outcome: &TurnOutcome) -> Reason {
        match outcome {
            TurnOutcome::Completed { reason } if reason == "output_limit" => Reason::MaxTokens,
            TurnOutcome::Completed { .. } => Reason::EndTurn,
            TurnOutcome::Cancelled { .. } => Reason::Cancelled,
            TurnOutcome::Failed { .. } if self.v2.stop != Stop::None => Reason::Cancelled,
            TurnOutcome::Failed { error } => failure(
                error,
                self.v2.activity.model.failure(id, outcome) == Some(FailureReason::AuthRejected),
            ),
        }
    }

    pub(super) fn recovered_turn(&mut self, read: Result<Box<TurnRead>, Error>) -> Option<Update> {
        let Ok(read) = read else {
            return self.settle_v2(failure(
                "Could not recover the accepted input's turn.",
                false,
            ));
        };
        let turn = read.turn?;
        let id = turn.turn_id;
        if self.v2.activity.recovered_ends.contains(&id) {
            return None;
        }
        if let Some(outcome) = turn.outcome {
            if self.projection.turn.as_ref() == Some(&id) {
                return self.end_v2(&id, &outcome);
            }
            self.v2.activity.recovered_ends.insert(id.clone());
            let reason = self.turn_reason(&id, &outcome);
            return self.settle_v2(reason);
        }
        if !turn.ended && self.projection.turn.is_none() && read.through >= self.projection.through
        {
            let active = self.active_v2();
            self.projection.turn = Some(id);
            return (!active).then(|| self.snapshot(None));
        }
        None
    }

    pub(in crate::gateway) fn pending_compactions(&self) -> Option<(u64, HashSet<u64>)> {
        let active = &self.v2.activity.compacting;
        (!active.is_empty()).then(|| (self.projection.through, active.clone()))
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
            .retain(|start| !starts.contains(start));
        self.settle_v2(Reason::Cancelled)
    }

    pub(in crate::gateway) fn sync_v2(
        &mut self,
        tasks: &[dim_agent_types::PendingExec],
        inputs: &[dim_agent_types::PendingInput],
        turn: Option<String>,
        moved: bool,
    ) -> Vec<Update> {
        let active = self.active_v2();
        self.projection.turn = turn;
        self.v2.sync_inputs(inputs, &self.config);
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
                updates.push(self.snapshot(reason));
            } else {
                updates.push(self.snapshot(None));
            }
        }
        updates
    }
    pub(in crate::gateway) fn switch_v2(&mut self) -> Option<Update> {
        let running =
            self.projection.turn.take().is_some() || !self.v2.activity.compacting.is_empty();
        self.v2.activity = Activity::default();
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
    pub(in crate::gateway) fn snapshot(&self, reason: Option<Reason>) -> Update {
        let background: Vec<_> = self
            .v2
            .activity
            .background
            .iter()
            .map(|id| v2::BackgroundWork::ToolCall(v2::BackgroundToolCall::new(id.clone())))
            .collect();
        Update::StateUpdate(if self.active_v2() {
            v2::StateUpdate::Running(v2::RunningStateUpdate::new().background(background))
        } else {
            v2::StateUpdate::Idle(
                v2::IdleStateUpdate::new()
                    .stop_reason(reason)
                    .background(background),
            )
        })
    }
    pub(in crate::gateway) fn leave_ancestor(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.v2.activity)
            .background
            .into_iter()
            .map(|id| Update::ToolCallUpdate(v2::ToolCallUpdate::new(id).status(Status::Cancelled)))
            .collect()
    }

    pub(in crate::gateway) fn project_v2(&mut self, event: &Event) -> Vec<Update> {
        let active = self.active_v2();
        let mut updates = Vec::new();
        let mut settled = None;
        let activity = &mut self.v2.activity;
        let projection = &mut self.projection;
        activity
            .model
            .event(&event.content, projection.turn.as_deref());
        match &event.content {
            EventContent::Input(d) => {
                if let Some(user) = &d.user {
                    projection.inputs.insert(event.id.clone(), user.clone());
                }
            }
            EventContent::InputConsumed(d) => {
                activity.released.remove(&d.input_id);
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
                activity.released.remove(&d.input_id);
                projection.inputs.remove(&d.input_id);
            }
            EventContent::InputApplied(d) => {
                activity.released.insert(d.input_id.clone());
                let user = projection.inputs.remove(&d.input_id);
                if activity.echoed.remove(&d.input_id) {
                    return updates;
                }
                let blocks = self
                    .v2
                    .pending
                    .iter()
                    .find(|p| p.holds(&d.input_id))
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
            EventContent::TurnStart(d) => projection.turn = Some(d.turn_id.clone()),
            EventContent::TurnEnd(d) => {
                return self.end_v2(&d.turn_id, &d.outcome).into_iter().collect();
            }
            EventContent::CompactionStart(_) => {
                activity.compacting.insert(event.sequence);
            }
            EventContent::Compaction(d)
                if d.start
                    .is_some_and(|start| activity.compacting.remove(&start)) =>
            {
                settled = Some(match &d.outcome {
                    ContextCompactionResult::Cancelled { .. } => Reason::Cancelled,
                    ContextCompactionResult::Failed { error, .. } => failure(error, false),
                    _ => Reason::EndTurn,
                });
            }
            EventContent::CompactionSummary(d)
                if d.start
                    .is_some_and(|start| activity.compacting.remove(&start)) =>
            {
                settled = Some(Reason::EndTurn);
            }
            EventContent::ExecStarted(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity.background.insert(id.clone()) {
                    updates.push(started(id, d.description.clone()));
                    updates.push(self.snapshot(None));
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
                    updates.push(self.snapshot(None));
                }
            }
            _ => {}
        }
        if let Some(reason) = settled {
            updates.extend(self.settle_v2(reason));
        } else if !active && self.active_v2() {
            updates.push(self.snapshot(None));
        }
        updates
    }
}
