use super::*;
use dim_agent_types::{ContentBlock, ContextCompactionResult, ExecStatus, markup};
use std::collections::BTreeSet;
use v2::{SessionUpdate as Update, StopReason as Reason, ToolCallStatus as Status};

#[derive(Default)]
pub(super) struct Activity {
    pub(super) released: HashSet<String>,
    pub(super) compacting: HashSet<u64>,
    background: BTreeSet<String>,
    model: LastModel,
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

impl Session {
    pub(in crate::gateway) fn progress_v2(&mut self, progress: Progress) -> Option<Update> {
        let (id, delta) = self.projection.progress_text(progress)?;
        chunk(id, delta, false)
    }
    pub(super) fn active_v2(&self) -> bool {
        self.projection.turn.is_some()
            || !self.v2.activity.compacting.is_empty()
            || !self.v2.commands.is_empty()
    }
    pub(super) fn snapshot(&self, reason: Option<Reason>) -> Update {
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
    pub(in crate::gateway) fn project_v2(&mut self, event: &Event) -> Vec<Update> {
        let active = self.active_v2();
        let mut updates = Vec::new();
        let mut reason = Reason::EndTurn;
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
            }
            EventContent::InputDeleted(d) => {
                activity.released.remove(&d.input_id);
                projection.inputs.remove(&d.input_id);
            }
            EventContent::InputApplied(d) => {
                activity.released.insert(d.input_id.clone());
                let user = projection.inputs.remove(&d.input_id);
                let blocks=self.v2.pending.iter().find(|p|matches!(&p.stage,Stage::Held(_,mid)|Stage::Withdrawing(mid) if mid==&d.input_id)).map(|p|p.blocks.clone()).or_else(||user.map(external));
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
            EventContent::TurnEnd(d) if projection.turn.as_ref() == Some(&d.turn_id) => {
                projection.turn = None;
                reason = match &d.outcome {
                    TurnOutcome::Completed { reason } if reason == "output_limit" => {
                        Reason::MaxTokens
                    }
                    TurnOutcome::Completed { .. } => Reason::EndTurn,
                    TurnOutcome::Cancelled { .. } => Reason::Cancelled,
                    TurnOutcome::Failed { .. } if self.v2.stop != Stop::None => Reason::Cancelled,
                    TurnOutcome::Failed { error } => failure(
                        error,
                        activity.model.failure(&d.turn_id, &d.outcome)
                            == Some(FailureReason::AuthRejected),
                    ),
                };
            }
            EventContent::CompactionStart(_) => {
                activity.compacting.insert(event.sequence);
            }
            EventContent::Compaction(d) => {
                if let Some(start) = d.start {
                    activity.compacting.remove(&start);
                }
                reason = match &d.outcome {
                    ContextCompactionResult::Cancelled { .. } => Reason::Cancelled,
                    ContextCompactionResult::Failed { error, .. } => failure(error, false),
                    _ => Reason::EndTurn,
                };
            }
            EventContent::CompactionSummary(d) => {
                if let Some(start) = d.start {
                    activity.compacting.remove(&start);
                }
            }
            EventContent::ExecStarted(d) => {
                let id = json!(["background", d.task_id]).to_string();
                if activity.background.insert(id.clone()) {
                    updates.push(Update::ToolCallUpdate(
                        v2::ToolCallUpdate::new(id)
                            .title(d.description.clone())
                            .kind(v2::ToolKind::Execute)
                            .status(Status::InProgress),
                    ));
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
        if active != self.active_v2() {
            updates.push(self.snapshot(Some(reason)));
        }
        updates
    }
}
