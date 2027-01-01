use super::*;
use crate::{
    interaction::Approval,
    projection::{compaction_id, compaction_meta, tool_id},
};
use dim_agent_types::{
    ApprovalDecision, ApprovalSource, CompactionTrigger, ContentBlock, ContextCompactionResult,
    TOOL_LIVE_FEATURE, ToolLiveBatch, ToolLivePhase, ToolLiveSnapshot, markup,
};
use v2::{SessionUpdate as Update, StopReason as Reason};

#[derive(Default)]
pub(crate) struct Live {
    snapshots: HashMap<String, ToolLiveSnapshot>,
}

impl Live {
    fn would_accept(&self, snapshot: &ToolLiveSnapshot) -> bool {
        self.snapshots
            .get(&snapshot.branch_id)
            .is_none_or(|current| snapshot.revision > current.revision)
    }

    pub(in crate::gateway) fn accept(
        &mut self,
        snapshot: ToolLiveSnapshot,
    ) -> Option<Option<ToolLiveBatch>> {
        if !self.would_accept(&snapshot) {
            return None;
        }
        let next = snapshot
            .batch
            .as_ref()
            .map(|batch| (batch.request_id.as_str(), batch.call_event_id.as_str()));
        let exited = self
            .snapshots
            .get(&snapshot.branch_id)
            .and_then(|previous| previous.batch.as_ref())
            .filter(|previous| {
                next != Some((
                    previous.request_id.as_str(),
                    previous.call_event_id.as_str(),
                ))
            })
            .cloned();
        self.snapshots.insert(snapshot.branch_id.clone(), snapshot);
        Some(exited)
    }

    pub(in crate::gateway) fn clear(&mut self) {
        self.snapshots.clear();
    }

    pub(in crate::gateway) fn into_snapshots(self) -> impl Iterator<Item = ToolLiveSnapshot> {
        self.snapshots.into_values()
    }

    pub(in crate::gateway) fn batch(&self, branch: &str) -> Option<&ToolLiveBatch> {
        self.snapshots
            .get(branch)
            .and_then(|snapshot| snapshot.batch.as_ref())
    }

    pub(in crate::gateway) fn waiting_status(
        &self,
        held: Option<&Self>,
        branch: &str,
        request_id: &str,
        call_id: &str,
    ) -> Option<bool> {
        let newer = held
            .and_then(|live| live.snapshots.get(branch))
            .filter(|snapshot| self.would_accept(snapshot));
        newer
            .or_else(|| self.snapshots.get(branch))
            .map(|snapshot| {
                snapshot
                    .waiting
                    .iter()
                    .any(|item| item.request_id == request_id && item.call_id == call_id)
            })
    }

    pub(in crate::gateway) fn is_waiting(
        &self,
        call: &dim_client::question::Call,
        held: Option<&Self>,
    ) -> bool {
        let waiting = |held| {
            self.waiting_status(held, &call.branch_id, &call.request_id, &call.call_id)
                == Some(true)
        };
        waiting(None) && (held.is_none() || waiting(held))
    }
}

pub(in crate::gateway) enum InteractionChange<'a> {
    Refresh,
    Snapshot,
    Event(&'a EventContent),
    Resumed,
}

#[derive(Clone)]
pub(super) struct ActiveCompaction {
    pub(super) manual: Option<u64>,
}

#[derive(Default)]
pub(in crate::gateway) struct Activity {
    pub(in crate::gateway) reported: bool,
    pub(in crate::gateway) config_through: u64,
    interrupted: bool,
    pub(super) pending_manual: Option<u64>,
    pub(super) user_messages: HashSet<String>,
    steering: Vec<String>,
    pub(in crate::gateway) inline: HashMap<String, Vec<Block>>,
    pub(super) compacting: std::collections::BTreeMap<u64, ActiveCompaction>,
    retire_through: Option<u64>,
    tools: HashSet<String>,
    batches: HashSet<(String, String)>,
    requires_action: bool,
    model: LastModel,
    pub(in crate::gateway) deferred: Option<Reason>,
    ended_through: u64,
}

impl Activity {
    pub(in crate::gateway) fn resume_live(&mut self, previous: &mut Self) {
        *self = Self {
            steering: std::mem::take(&mut self.steering),
            user_messages: std::mem::take(&mut self.user_messages),
            config_through: self.config_through,
            reported: false,
            ..std::mem::take(previous)
        };
    }

    pub(in crate::gateway) fn manual(&self) -> Option<u64> {
        self.compacting
            .values()
            .filter_map(|active| active.manual)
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
}

impl Session {
    fn finish_compaction(&mut self, start: Option<u64>, command: Option<u64>) -> bool {
        let activity = &mut self.v2.activity;
        let operation = start.and_then(|id| activity.compacting.remove(&id));
        if command == activity.pending_manual {
            activity.pending_manual = None;
        }
        if let Some(manual) = command.or_else(|| operation.as_ref().and_then(|a| a.manual)) {
            self.v2
                .retire_compaction_stops_through(&self.projection.branch, manual);
        }
        operation.is_some()
    }
}

fn text(value: String) -> Block {
    Block::Text(v2::TextContent::new(value))
}

fn compaction_update(
    known: &mut std::collections::BTreeMap<String, v2::CompactionUpdate>,
    branch: &str,
    start: u64,
    status: v2::CompactionStatus,
    error: Option<String>,
    details: Option<(&str, Value)>,
    turn: Option<&str>,
) -> Option<Update> {
    let id = compaction_id(branch, start);
    if known.get(&id).is_some_and(|old| {
        old.status.value() != Some(&v2::CompactionStatus::InProgress)
            || status == v2::CompactionStatus::InProgress
    }) {
        return None;
    }
    let mut update = v2::CompactionUpdate::new(id.clone()).status(status);
    if let Some(error) = error {
        update = update.error(error);
    }
    let mut meta = turn.map(crate::lody::turn_meta_v2).unwrap_or_default();
    if let Some((key, value)) = details {
        meta.entry(crate::protocol::LODY.to_owned())
            .or_insert_with(|| json!({}))[key] = value;
    }
    if !meta.is_empty() {
        update = update.meta(meta);
    }
    known.insert(id, update.clone());
    Some(Update::CompactionUpdate(update))
}

fn chunk(id: String, delta: String, thought: bool, turn: Option<&str>) -> Option<Update> {
    if delta.is_empty() {
        return None;
    }
    let meta = turn.map(crate::lody::turn_meta_v2);
    Some(if thought {
        Update::AgentThoughtChunk(
            v2::ContentChunk::new(text(delta), format!("thought:{id}")).meta(meta),
        )
    } else {
        Update::AgentMessageChunk(v2::ContentChunk::new(text(delta), id).meta(meta))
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
        event_id: &str,
        event: &EventContent,
    ) {
        let Some(turn) = turn else { return };
        let tools = &mut self.activity.tools;
        let batches = &mut self.activity.batches;
        match event {
            EventContent::ToolCall(batch) if batch.turn_id == turn => {
                batches.insert((batch.request_id.clone(), event_id.to_owned()));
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
                if let Some(call_event_id) = &d.call_event_id {
                    batches.remove(&(d.request_id.clone(), call_event_id.clone()));
                } else {
                    batches.retain(|(request_id, _)| request_id != &d.request_id);
                }
                for result in &d.results {
                    tools.remove(&tool_id(branch, &d.request_id, &result.call_id));
                }
            }
            _ => {}
        }
    }
}

impl Session {
    pub(in crate::gateway) fn adopt_tool_live(&mut self, snapshot: ToolLiveSnapshot) -> bool {
        let branch = snapshot.branch_id.clone();
        let Some(exited) = self.v2.live.accept(snapshot) else {
            return false;
        };
        if let Some(batch) = exited
            && branch == self.projection.branch
            && self
                .v2
                .activity
                .batches
                .remove(&(batch.request_id.clone(), batch.call_event_id))
        {
            for call in &batch.calls {
                self.v2
                    .activity
                    .tools
                    .remove(&tool_id(&branch, &batch.request_id, &call.call_id));
            }
        }
        true
    }

    fn matching_live_batch(&self) -> Option<&ToolLiveBatch> {
        let batch = self.v2.live.batch(&self.projection.branch)?;
        self.v2
            .activity
            .batches
            .iter()
            .any(|(request_id, call_event_id)| {
                request_id == &batch.request_id && call_event_id == &batch.call_event_id
            })
            .then_some(batch)
    }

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
        if !self.v2.commands.is_empty() || !self.v2.activity.compacting.is_empty() {
            return self.waiting_v2(false);
        }
        let mut permissions = HashSet::new();
        let mut turn_permission = false;
        for approval in interactions
            .values()
            .filter(|request| request.session == id)
            .filter_map(|request| request.approval.as_ref())
        {
            if let Some(call) = self.permission_call(approval) {
                permissions.insert(call);
            } else if approval.turn_permission(branch, turn) {
                turn_permission = true;
            }
        }
        if let Some(batch) = self.matching_live_batch() {
            if batch
                .calls
                .iter()
                .any(|call| call.phase == ToolLivePhase::Active)
            {
                return self.waiting_v2(false);
            }
        } else if !self.v2.activity.tools.is_subset(&permissions) {
            return self.waiting_v2(false);
        }
        let live_questions = self.config.methods.contains(TOOL_LIVE_FEATURE);
        let question = self.config.methods.contains("session.question.respond")
            && self.questions.calls().any(|call| {
                call.branch_id == *branch
                    && (!live_questions || self.v2.live.is_waiting(call, None))
            });
        let waiting = question || turn_permission || !permissions.is_empty();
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
        if approval.turn_permission(&self.projection.branch, self.projection.turn.as_deref()?) {
            if self.v2.switching.is_some() || self.config_delivery != resume::ConfigDelivery::Live {
                return None;
            }
            return self.interaction_update(
                &approval.session_id,
                interactions,
                InteractionChange::Resumed,
            );
        }
        let id = self.permission_call(approval)?;
        let denied = matches!(decision, Some(ApprovalDecision::Deny));
        if denied {
            self.v2.activity.tools.remove(&id);
        }
        let managed = self.matching_live_batch().is_some_and(|batch| {
            matches!(
                approval.source.as_ref(),
                Some(ApprovalSource::Tool {
                    request_id,
                    call_id,
                    ..
                }) if request_id == &batch.request_id
                    && batch.calls.iter().any(|call| call.call_id == *call_id)
            )
        });
        if denied || managed {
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

fn deferred_input(event: &Event, turn: Option<&str>) -> bool {
    turn.is_some()
        && matches!(&event.content,
        EventContent::InputApplied(d) if d.mode == Some(InputMode::Steer))
}

fn stored_image(block: &ContentBlock) -> bool {
    matches!(block,ContentBlock::Image {source} if source.data.is_none() && source.url.is_none())
}

async fn load_images(
    files: ReplayReader<'_>,
    id: &str,
    user: &mut UserInput,
    replay: bool,
) -> Result<(), Error> {
    for block in &mut user.content {
        if !stored_image(block) {
            continue;
        }
        let ContentBlock::Image { source } = block else {
            unreachable!()
        };
        let data = match source.file_id.as_deref() {
            Some(file) => files.data(id, file).await,
            None => Err(Error::internal_error()),
        };
        match data {
            Ok(Some(data)) => source.data = Some(data),
            Err(e) if replay => return Err(e),
            _ => {
                *block = ContentBlock::Text {
                    text: UNAVAILABLE_IMAGE.into(),
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(in crate::gateway) enum ImageRead {
    User(UserInput),
    Tool {
        call: Box<v2::ToolCallUpdate>,
        output: tools::Output,
        deadline: tokio::time::Instant,
        foreground: Option<String>,
    },
}

impl ImageRead {
    pub(in crate::gateway) async fn load(
        self,
        files: ReplayReader<'_>,
        id: &str,
        input: String,
    ) -> Result<Update, Error> {
        match self {
            Self::User(mut user) => {
                load_images(files, id, &mut user, files.static_read.is_some()).await?;
                Ok(Update::UserMessage(
                    v2::UserMessage::new(input).content(external(user)),
                ))
            }
            Self::Tool {
                call,
                output,
                deadline,
                ..
            } => tools::loaded_result(files, id, *call, output, deadline).await,
        }
    }
}

impl Session {
    fn image_inputs<'a>(&'a self, event: &'a Event, turn: Option<&str>) -> &'a [String] {
        match &event.content {
            EventContent::InputApplied(d) if !deferred_input(event, turn) => {
                std::slice::from_ref(&d.input_id)
            }
            EventContent::InputConsumed(d) => std::slice::from_ref(&d.input_id),
            EventContent::InputDeleted(d) if self.v2.activity.steering.contains(&d.input_id) => {
                std::slice::from_ref(&d.input_id)
            }
            EventContent::TurnEnd(_) => &self.v2.activity.steering,
            _ => &[],
        }
    }

    pub(in crate::gateway) fn live_images(
        &self,
        event: &Event,
        turn: Option<&str>,
    ) -> Vec<(String, ImageRead)> {
        self.image_inputs(event, turn)
            .iter()
            .filter_map(|input| {
                let user = self.projection.inputs.get(input)?;
                if self.v2.delivery.shown.messages.contains(input)
                    || self.v2.activity.inline.contains_key(input)
                    || self.v2.pending.iter().any(|p| {
                        p.input
                            .as_ref()
                            .is_some_and(|i| &i.id == input && i.origin != Origin::Replacement)
                    })
                {
                    return None;
                }
                user.content
                    .iter()
                    .any(stored_image)
                    .then(|| (input.clone(), ImageRead::User(user.clone())))
            })
            .collect()
    }

    pub(in crate::gateway) async fn hydrate_v2(
        &mut self,
        files: ReplayReader<'_>,
        id: &str,
        event: &Event,
    ) -> Result<(), Error> {
        for input in self
            .image_inputs(event, self.projection.turn.as_deref())
            .to_vec()
        {
            if let Some(user) = self.projection.inputs.get_mut(&input) {
                load_images(files, id, user, true).await?;
            }
        }
        Ok(())
    }

    pub(in crate::gateway) fn stop_waiting_for_images(&mut self) -> Option<Update> {
        if self.images.waiting.is_empty() {
            return None;
        }
        self.images.waiting.clear();
        self.deferred_idle()
    }

    pub(in crate::gateway) fn deferred_idle(&mut self) -> Option<Update> {
        if self.active_v2() {
            return None;
        }
        let reason = self.v2.activity.deferred.take();
        self.snapshot(reason)
    }

    pub(in crate::gateway) fn has_command_v2(&self) -> bool {
        !self.v2.commands.is_empty()
    }

    pub(in crate::gateway) fn merge_reason(
        previous: Option<Reason>,
        next: Option<Reason>,
    ) -> Option<Reason> {
        let Some(reason) = next else { return previous };
        Some(match (previous, reason) {
            (Some(previous @ Reason::Error(_)), _) => previous,
            (_, error @ Reason::Error(_)) => error,
            (Some(Reason::Cancelled), _) | (_, Reason::Cancelled) => Reason::Cancelled,
            (Some(Reason::MaxTokens), Reason::EndTurn) => Reason::MaxTokens,
            (_, reason) => reason,
        })
    }

    pub(super) fn settle_v2(&mut self, reason: Reason) -> Option<Update> {
        let reason = Self::merge_reason(self.v2.activity.deferred.take(), Some(reason));
        if self.active_v2() || !self.images.waiting.is_empty() {
            self.v2.activity.deferred = reason;
            None
        } else {
            self.snapshot(reason)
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
        self.v2.activity.batches.clear();
        let required_action = std::mem::take(&mut self.v2.activity.requires_action);
        let cancelled = std::mem::take(&mut self.v2.activity.interrupted)
            && self.projection.turn.as_deref() == Some(id);
        let mut updates = Vec::new();
        if !self.active_v2() {
            updates.extend(self.stop_waiting_for_images());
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
        updates.extend(self.v2.tools.finish_turn(
            &self.projection.branch,
            id,
            outcome,
            self.turn_ids,
        ));
        if self.v2.switching.is_none()
            && self.config_delivery == resume::ConfigDelivery::Live
            && self.removal.is_none()
        {
            self.images.wait_for_turn(id);
            if required_action && !self.images.waiting.is_empty() {
                updates.extend(self.snapshot(None));
            }
        }
        updates.extend(self.settle_v2(reason));
        updates
    }

    pub(in crate::gateway) fn active_compactions(&self, through: Option<u64>) -> Vec<Update> {
        self.v2
            .activity
            .compacting
            .keys()
            .copied()
            .filter(|start| through.is_none_or(|cut| *start <= cut))
            .filter_map(|start| {
                self.v2
                    .compactions
                    .get(&compaction_id(&self.projection.branch, start))
            })
            .filter(|u| u.status.value() == Some(&v2::CompactionStatus::InProgress))
            .cloned()
            .map(Update::CompactionUpdate)
            .collect()
    }

    fn cancel_compaction(&self, start: u64, reason: &str) -> Option<Update> {
        let active = self
            .v2
            .compactions
            .get(&compaction_id(&self.projection.branch, start))?;
        (active.status.value() == Some(&v2::CompactionStatus::InProgress)).then(|| {
            Update::CompactionUpdate(
                active
                    .clone()
                    .status(v2::CompactionStatus::Cancelled)
                    .error(reason.to_owned()),
            )
        })
    }

    pub(in crate::gateway) fn cancel_active_compactions(&mut self, reason: &str) -> Vec<Update> {
        std::mem::take(&mut self.v2.activity.compacting)
            .into_keys()
            .filter_map(|start| self.cancel_compaction(start, reason))
            .collect()
    }

    pub(in crate::gateway) fn refresh_compactions(&self, incoming: &Activity) -> Vec<Update> {
        self.v2
            .activity
            .compacting
            .keys()
            .filter(|start| !incoming.compacting.contains_key(start))
            .filter_map(|&start| self.cancel_compaction(start, "Cancelled: default branch changed"))
            .collect()
    }

    pub(in crate::gateway) fn retire_compactions(&mut self) -> Vec<Update> {
        let activity = &mut self.v2.activity;
        let Some(through) = activity.retire_through.take() else {
            return Vec::new();
        };
        activity.pending_manual = activity.pending_manual.filter(|&id| id > through);
        if activity.compacting.is_empty() {
            return Vec::new();
        }
        let retired: Vec<_> = activity
            .compacting
            .range(..=through)
            .map(|(&start, _)| start)
            .collect();
        if retired.is_empty() {
            return Vec::new();
        }
        activity.compacting.retain(|&start, _| start > through);
        let mut updates: Vec<_> = retired
            .into_iter()
            .filter_map(|start| self.cancel_compaction(start, "Cancelled: App Server restarted"))
            .collect();
        if self.v2.activity.compacting.is_empty() {
            updates.extend(self.settle_v2(Reason::Cancelled));
        }
        updates
    }

    pub(in crate::gateway) fn switch_v2(&mut self) -> Vec<Update> {
        self.images.leave_branch();
        let running =
            self.projection.turn.take().is_some() || !self.v2.activity.compacting.is_empty();
        let previous = std::mem::take(&mut self.v2.activity);
        let mut updates: Vec<_> = previous
            .compacting
            .into_keys()
            .filter_map(|start| self.cancel_compaction(start, "Cancelled: default branch changed"))
            .collect();
        if previous.interrupted {
            updates.extend(self.settle_v2(Reason::Cancelled));
        } else if running {
            updates.extend(self.settle_v2(failure(
                "The default branch changed. Work is still running on the previous branch.",
                false,
            )));
        }
        if let Some(read) = &mut self.goal.read {
            read.through = 0;
            if read.goal.take().is_some() {
                updates.push(crate::lody::goal_update_v2(None));
            }
        }
        updates
    }
    pub(in crate::gateway) fn progress_v2(&mut self, progress: Progress) -> Option<Update> {
        let (id, delta) = self.projection.progress_text(progress)?;
        chunk(
            id,
            delta,
            false,
            self.turn_ids
                .then_some(self.projection.turn.as_deref())
                .flatten(),
        )
    }
    pub(in crate::gateway) fn active_v2(&self) -> bool {
        self.projection.turn.is_some()
            || !self.v2.activity.compacting.is_empty()
            || !self.v2.commands.is_empty()
    }
    fn background_changed(&mut self) -> Option<Update> {
        if self.v2.close_report == Some(CloseReport::Idle) {
            self.v2.close_report = Some(CloseReport::BackgroundChanged);
        }
        self.snapshot(None)
    }
    pub(in crate::gateway) fn background(&self) -> Vec<v2::BackgroundWork> {
        let mut background = self
            .v2
            .tools
            .background(&self.projection.branch, &self.v2.delivery.shown);
        background.extend(self.v2.subagents.background());
        background
    }
    pub(in crate::gateway) fn snapshot(&mut self, reason: Option<Reason>) -> Option<Update> {
        let running = self.active_v2() || !self.images.waiting.is_empty();
        if let Some(reported) = &mut self.v2.close_report {
            if running || *reported != CloseReport::Running {
                return None;
            }
            *reported = CloseReport::Idle;
        }
        let background = self.background();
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
    pub(in crate::gateway) fn tool_updates(
        &mut self,
        event: &Event,
        view: tools::View<'_>,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Vec<Update> {
        let view = if self.v2.switching.is_some()
            && matches!(
                event.content,
                EventContent::TurnStart(_) | EventContent::TurnEnd(_)
            ) {
            tools::View::Switching(match view {
                tools::View::Current | tools::View::Recovering => &self.projection.branch,
                tools::View::Switching(branch) | tools::View::Tracked(branch) => branch,
            })
        } else {
            view
        };
        let before = self.background();
        let mut updates = self.v2.tools.event(
            &self.projection.branch,
            &self.cwd,
            &event.content,
            event.sequence,
            view,
            images,
            self.turn_ids,
        );
        if before != self.background() {
            updates.extend(self.background_changed());
        }
        updates
    }

    pub(in crate::gateway) fn subagent_updates(
        &mut self,
        root: &str,
        tracked_branch: Option<&str>,
        event: &Event,
    ) -> Vec<subagents::Sent> {
        let before = self.v2.subagents.background();
        let mut sent = Vec::new();
        match tracked_branch {
            Some(branch) => self
                .v2
                .subagents
                .tracked_event(root, branch, event, &mut sent),
            None => self
                .v2
                .subagents
                .event(root, &self.projection.branch, event, &mut sent),
        }
        if sent.is_empty()
            && let Some(map) = &self.followers
        {
            use dim_agent_types::CollaborationDelivery::Ok as Delivered;
            let member = match &event.content {
                EventContent::CollaborationDelivered(d) => match &d.delivery {
                    Delivered { session_id, .. } => Some(session_id),
                    _ => None,
                },
                EventContent::CollaborationResult(d) => Some(&d.session_id),
                _ => None,
            };
            if let Some(id) = member
                && let Some(tx) = map
                    .get(&subagents::child_id(root, id))
                    .and_then(|f| f.tx.as_ref())
            {
                tx.send_modify(|_| {});
            }
        }
        self.subagent_background(before, &mut sent);
        sent
    }

    pub(in crate::gateway) fn subagent_background(
        &mut self,
        before: Vec<v2::BackgroundWork>,
        sent: &mut Vec<subagents::Sent>,
    ) {
        if before != self.v2.subagents.background()
            && let Some(update) = self.background_changed()
        {
            sent.push(subagents::Sent::Parent(update));
        }
    }

    pub(in crate::gateway) fn project_v2(
        &mut self,
        event: &Event,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Vec<Update> {
        let turn = self.projection.turn.clone();
        let mut updates = self.content_v2(event, turn.as_deref());
        updates.extend(self.activity_v2(event, images));
        updates.extend(self.advance_preview_v2(event, turn.as_deref()));
        updates
    }

    pub(in crate::gateway) fn advance_preview_v2(
        &mut self,
        event: &Event,
        turn: Option<&str>,
    ) -> Option<Update> {
        let (id, delta) = self.projection.advance_preview(event, turn)?;
        chunk(id, delta, false, turn.filter(|_| self.turn_ids))
    }

    fn released_message(&mut self, input: &str, turn: Option<&str>) -> Option<Update> {
        let user = self.projection.inputs.remove(input);
        let activity = &mut self.v2.activity;
        let blocks = activity.inline.remove(input);
        let mut message = v2::UserMessage::new(input.to_owned());
        let patch = turn.is_some() && activity.user_messages.remove(input);
        if !patch {
            if self.v2.delivery.shown.messages.contains(input) {
                return None;
            }
            let content = blocks
                .or_else(|| user.map(external))
                .filter(|b| !b.is_empty())?;
            message = message.content(content);
            if self.turn_ids && turn.is_none() {
                activity.user_messages.insert(input.to_owned());
            }
        }
        if self.turn_ids
            && let Some(turn) = turn
        {
            message = message.meta(crate::lody::turn_meta_v2(turn));
        }
        Some(Update::UserMessage(message))
    }

    pub(in crate::gateway) fn content_v2(
        &mut self,
        event: &Event,
        turn: Option<&str>,
    ) -> Vec<Update> {
        let mut updates = Vec::new();
        let turn_ids = self.turn_ids;
        let activity = &mut self.v2.activity;
        let projection = &mut self.projection;
        match &event.content {
            EventContent::Input(d) => {
                if let Some(user) = &d.user {
                    projection.inputs.insert(event.id.clone(), user.clone());
                }
            }
            EventContent::InputConsumed(d) => {
                activity.steering.retain(|id| *id != d.input_id);
                updates.extend(self.released_message(&d.input_id, turn));
            }
            EventContent::InputDeleted(d) => {
                if let Some(i) = activity.steering.iter().position(|id| *id == d.input_id) {
                    activity.steering.remove(i);
                    updates.extend(self.released_message(&d.input_id, None));
                } else {
                    projection.inputs.remove(&d.input_id);
                    activity.inline.remove(&d.input_id);
                }
                self.v2.activity.user_messages.remove(&d.input_id);
            }
            EventContent::InputApplied(d) => {
                if let Some(p) = self.v2.pending.iter_mut().find(|p| {
                    p.input.as_ref().is_some_and(|input| {
                        input.id == d.input_id && input.origin != Origin::Replacement
                    })
                }) {
                    activity
                        .inline
                        .insert(d.input_id.clone(), std::mem::take(&mut p.blocks));
                }
                if deferred_input(event, turn) {
                    activity.steering.push(d.input_id.clone());
                } else {
                    updates.extend(self.released_message(&d.input_id, None));
                }
            }
            EventContent::TurnEnd(_) => {
                for input in std::mem::take(&mut activity.steering) {
                    updates.extend(self.released_message(&input, None));
                }
            }
            EventContent::Text(d) => updates.extend(chunk(
                d.request_id.clone(),
                projection.committed_text(&d.request_id, &d.delta, false),
                false,
                turn_ids.then_some(d.turn_id.as_str()),
            )),
            EventContent::Thinking(d) => updates.extend(chunk(
                d.request_id.clone(),
                projection.committed_text(&d.request_id, &d.delta, true),
                true,
                turn_ids.then_some(d.turn_id.as_str()),
            )),
            _ => {}
        }
        updates
    }

    pub(in crate::gateway) fn activity_v2(
        &mut self,
        event: &Event,
        images: &mut Vec<(String, ImageRead)>,
    ) -> Vec<Update> {
        let active = self.active_v2();
        let mut updates = Vec::new();
        if !self.images.waiting.is_empty()
            && !active
            && match &event.content {
                EventContent::TurnStart(_) => true,
                EventContent::CompactionStart(data) => {
                    data.trigger != CompactionTrigger::Manual
                        || data
                            .command
                            .or(self.v2.activity.pending_manual)
                            .is_none_or(|command| command >= self.v2.activity.ended_through)
                }
                _ => false,
            }
        {
            updates.extend(self.stop_waiting_for_images());
        }
        let mut settled = None;
        self.v2.track_tools(
            &self.projection.branch,
            self.projection.turn.as_deref(),
            &event.id,
            &event.content,
        );
        let activity = &mut self.v2.activity;
        let projection = &mut self.projection;
        activity.model.event(&event.content, None);
        match &event.content {
            EventContent::TurnStart(d) => {
                if projection.turn.as_ref() != Some(&d.turn_id) {
                    activity.tools.clear();
                    activity.batches.clear();
                    activity.requires_action = false;
                }
                activity.interrupted = false;
                projection.turn = Some(d.turn_id.clone());
                self.v2
                    .retire_compaction_stops_through(&projection.branch, event.sequence);
            }
            EventContent::StopInterrupt if projection.turn.is_some() => {
                activity.interrupted = true;
            }
            EventContent::TurnEnd(d) => {
                return self.end_v2(event.sequence, &d.turn_id, &d.outcome);
            }
            EventContent::Compact => activity.pending_manual = Some(event.sequence),
            EventContent::CompactionStart(data) => {
                let manual = (data.trigger == CompactionTrigger::Manual).then(|| {
                    data.command
                        .or(activity.pending_manual.take())
                        .unwrap_or(event.sequence)
                });
                let fresh = activity
                    .compacting
                    .insert(event.sequence, ActiveCompaction { manual })
                    .is_none();
                if fresh {
                    updates.extend(compaction_update(
                        &mut self.v2.compactions,
                        &projection.branch,
                        event.sequence,
                        v2::CompactionStatus::InProgress,
                        None,
                        None,
                        self.turn_ids.then_some(data.turn_id.as_deref()).flatten(),
                    ));
                }
            }
            EventContent::Compaction(d) => {
                let start = d.start.unwrap_or(event.sequence);
                let (status, error) = match &d.outcome {
                    ContextCompactionResult::Completed { .. }
                    | ContextCompactionResult::Skipped { .. } => {
                        (v2::CompactionStatus::Completed, None)
                    }
                    ContextCompactionResult::Failed { error, .. } => {
                        (v2::CompactionStatus::Failed, Some(error.clone()))
                    }
                    ContextCompactionResult::Cancelled { reason } => (
                        v2::CompactionStatus::Cancelled,
                        Some(format!("Cancelled: {reason}")),
                    ),
                };
                updates.extend(compaction_update(
                    &mut self.v2.compactions,
                    &projection.branch,
                    start,
                    status,
                    error,
                    match &d.outcome {
                        ContextCompactionResult::Completed {
                            strategy,
                            diagnostics,
                            ..
                        } => compaction_meta(strategy, &diagnostics.strategy.missing_sections()),
                        _ => None,
                    },
                    self.turn_ids.then_some(d.turn_id.as_deref()).flatten(),
                ));
                if !self.finish_compaction(d.start, d.command) {
                    return updates;
                }
                settled = Some(match &d.outcome {
                    ContextCompactionResult::Cancelled { .. } => Reason::Cancelled,
                    ContextCompactionResult::Failed { error, .. } => failure(error, false),
                    _ => Reason::EndTurn,
                });
            }
            EventContent::CompactionSummary(d) => {
                let start = d.start.unwrap_or(event.sequence);
                let turn = self
                    .turn_ids
                    .then_some(projection.turn.as_deref())
                    .flatten();
                updates.extend(compaction_update(
                    &mut self.v2.compactions,
                    &projection.branch,
                    start,
                    v2::CompactionStatus::Completed,
                    None,
                    compaction_meta(&d.strategy, &d.missing_sections),
                    turn,
                ));
                settled = self
                    .finish_compaction(d.start, None)
                    .then_some(Reason::EndTurn);
            }
            _ => {
                return self.tool_updates(event, tools::View::Current, images);
            }
        }
        if let Some(reason) = settled {
            updates.extend(self.settle_v2(reason));
        } else if !active && self.active_v2() && self.images.waiting.is_empty() {
            updates.extend(self.snapshot(None));
        }
        updates
    }
}
