use super::*;
use std::collections::BTreeMap;
use v2::{BackgroundSubagent, BackgroundWork, SessionUpdate as Update, StateUpdate};

pub(in crate::gateway) type Reported = HashMap<String, (Option<StateUpdate>, Option<String>)>;

pub(in crate::gateway) enum Sent {
    Parent(Update),
    Child(String, Update),
}

enum Sink<'a> {
    Live(&'a mut Vec<Sent>),
    Replay(&'a mut Vec<Update>),
}

pub(in crate::gateway) fn child_id(root: &str, member: &str) -> String {
    json!(["subagent", root, member]).to_string()
}

pub(in crate::gateway) fn is_child_id(id: &str) -> bool {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(id) else {
        return false;
    };
    items.len() == 3
        && items[0].as_str() == Some("subagent")
        && items[1].is_string()
        && items[2].is_string()
}

fn unknown_state() -> StateUpdate {
    StateUpdate::Unknown(v2::UnknownStateUpdate::new())
}

fn outcome_state(outcome: &dim_agent_types::CollaborationOutcome) -> StateUpdate {
    match outcome {
        dim_agent_types::CollaborationOutcome::Completed => {
            StateUpdate::Idle(v2::IdleStateUpdate::new().stop_reason(v2::StopReason::EndTurn))
        }
        dim_agent_types::CollaborationOutcome::Failed { reason } => {
            let error = v2::Error::new(-32603, reason.clone());
            StateUpdate::Idle(
                v2::IdleStateUpdate::new().stop_reason(v2::StopReason::Error(
                    v2::ErrorStopReason::new().error(error),
                )),
            )
        }
        dim_agent_types::CollaborationOutcome::Cancelled { .. } => {
            StateUpdate::Idle(v2::IdleStateUpdate::new().stop_reason(v2::StopReason::Cancelled))
        }
    }
}

struct HeldDelivery {
    op: String,
    position: (String, u64),
    title: Option<String>,
}

struct Member {
    session: String,
    title: Option<String>,
    announced: bool,
    state: Option<StateUpdate>,
    state_op: Option<String>,
    current: Option<String>,
    confirmed: bool,
    waiting: Option<HeldDelivery>,
    position: Option<(String, u64)>,
}

impl Member {
    fn set_title(&mut self, title: Option<String>) -> Option<String> {
        let update = title.filter(|t| self.title.as_deref() != Some(t.as_str()));
        if let Some(t) = &update {
            self.title = Some(t.clone());
        }
        update
    }
}

#[derive(Default)]
pub(in crate::gateway) struct Subagents {
    pending: HashMap<String, Option<String>>,
    ops: HashMap<String, String>,
    ended: HashSet<String>,
    members: BTreeMap<String, Member>,
}

impl Subagents {
    pub(in crate::gateway) fn owns_child(&self, id: &str) -> bool {
        self.members
            .values()
            .any(|member| member.announced && member.session == id)
    }

    pub(in crate::gateway) fn background(&self) -> Vec<BackgroundWork> {
        self.members
            .values()
            .filter(|member| {
                member.announced
                    && matches!(
                        member.state,
                        Some(
                            StateUpdate::Running(_)
                                | StateUpdate::RequiresAction(_)
                                | StateUpdate::Unknown(_)
                        )
                    )
            })
            .map(|member| BackgroundWork::Subagent(BackgroundSubagent::new(member.session.clone())))
            .collect()
    }

    pub(in crate::gateway) fn ensure_announced(
        &mut self,
        root: &str,
        branch: &str,
        session_id: &str,
        delegation_id: &str,
        sent: &mut Vec<Sent>,
    ) -> String {
        if let Some(member) = self.members.get(session_id)
            && member.announced
        {
            return member.session.clone();
        }
        let title = self.pending.remove(delegation_id).flatten();
        self.register(root, branch, 0, session_id, delegation_id, title);
        self.announce_if_needed(session_id, sent);
        self.members[session_id].session.clone()
    }

    pub(in crate::gateway) fn event(
        &mut self,
        root: &str,
        branch: &str,
        event: &Event,
        sent: &mut Vec<Sent>,
    ) {
        self.apply_event(root, branch, event, &mut Sink::Live(sent));
    }

    pub(in crate::gateway) fn tracked_event(
        &mut self,
        root: &str,
        branch: &str,
        event: &Event,
        sent: &mut Vec<Sent>,
    ) {
        let tracked = match &event.content {
            EventContent::CollaborationDelivered(data) => {
                self.pending.contains_key(&data.op_event_id)
            }
            EventContent::CollaborationResult(data) => {
                self.ops.contains_key(&data.request_event_id)
                    || self.pending.contains_key(&data.request_event_id)
            }
            _ => false,
        };
        if tracked {
            self.event(root, branch, event, sent);
        }
    }

    pub(in crate::gateway) fn replay_event(
        &mut self,
        root: &str,
        branch: &str,
        event: &Event,
        updates: &mut Vec<Update>,
    ) {
        self.apply_event(root, branch, event, &mut Sink::Replay(updates));
    }

    fn apply_event(&mut self, root: &str, branch: &str, event: &Event, sink: &mut Sink<'_>) {
        match &event.content {
            EventContent::CollaborationRequest(data) => {
                self.pending.insert(event.id.clone(), data.title.clone());
            }
            EventContent::CollaborationDelivered(data) => match &data.delivery {
                dim_agent_types::CollaborationDelivery::Ok { session_id, .. } => {
                    let title = if let Some(title) = self.pending.remove(&data.op_event_id) {
                        title
                    } else if self
                        .ops
                        .get(&data.op_event_id)
                        .is_some_and(|member| member == session_id)
                        && self.members.get(session_id).is_some_and(|member| {
                            member.current.as_deref() == Some(data.op_event_id.as_str())
                                && member.state.is_none()
                        })
                    {
                        None
                    } else {
                        return;
                    };
                    if matches!(sink, Sink::Live(_))
                        && let Some(member) = self.members.get_mut(session_id)
                        && member.confirmed
                        && member
                            .current
                            .as_ref()
                            .is_some_and(|op| op != &data.op_event_id)
                    {
                        self.ops
                            .insert(data.op_event_id.clone(), session_id.clone());
                        member.waiting = Some(HeldDelivery {
                            op: data.op_event_id.clone(),
                            position: (branch.to_owned(), event.sequence),
                            title,
                        });
                        return;
                    }
                    let title_update = self.register(
                        root,
                        branch,
                        event.sequence,
                        session_id,
                        &data.op_event_id,
                        title,
                    );
                    self.emit_announce(session_id, title_update.as_deref(), sink);
                    if let Some(member) = self.members.get_mut(session_id) {
                        member.state_op = Some(data.op_event_id.clone());
                    }
                    match sink {
                        Sink::Live(sent) => {
                            let running = StateUpdate::Running(v2::RunningStateUpdate::new());
                            self.report(session_id, running, title_update, sent);
                        }
                        Sink::Replay(_) => {
                            if let Some(member) = self.members.get_mut(session_id) {
                                member.state = Some(unknown_state());
                            }
                        }
                    }
                }
                dim_agent_types::CollaborationDelivery::Error { .. } => {
                    self.pending.remove(&data.op_event_id);
                }
            },
            EventContent::CollaborationResult(data) => {
                self.ended.insert(data.request_event_id.clone());
                let (session_id, title_update) =
                    if let Some(member_id) = self.ops.get(&data.request_event_id) {
                        (member_id.clone(), None)
                    } else if let Some(title) = self.pending.remove(&data.request_event_id) {
                        let title_update = self.register(
                            root,
                            branch,
                            event.sequence,
                            &data.session_id,
                            &data.request_event_id,
                            title,
                        );
                        self.emit_announce(&data.session_id, title_update.as_deref(), sink);
                        (data.session_id.clone(), title_update)
                    } else {
                        return;
                    };
                let Some(member) = self.members.get_mut(&session_id) else {
                    return;
                };
                if member
                    .waiting
                    .as_ref()
                    .is_some_and(|next| next.op == data.request_event_id)
                {
                    member.waiting = None;
                    return;
                }
                let missing_reason = member.current.is_none()
                    && member.state_op.as_ref() == Some(&data.request_event_id)
                    && matches!(
                        &member.state,
                        Some(StateUpdate::Idle(idle)) if idle.stop_reason.is_none()
                    );
                if member.current.as_ref() != Some(&data.request_event_id) && !missing_reason {
                    return;
                }
                let state = outcome_state(&data.outcome);
                member.current = None;
                member.position = None;
                member.state_op = Some(data.request_event_id.clone());
                match sink {
                    Sink::Live(sent) => {
                        let waiting = member.waiting.take();
                        self.report(&session_id, state, title_update, sent);
                        if let Some(next) = waiting
                            && !self.ended.contains(&next.op)
                        {
                            let member = self.members.get_mut(&session_id).unwrap();
                            member.state_op = Some(next.op.clone());
                            member.current = Some(next.op);
                            member.position = Some(next.position);
                            let title = member.set_title(next.title);
                            self.report(
                                &session_id,
                                StateUpdate::Running(v2::RunningStateUpdate::new()),
                                title,
                                sent,
                            );
                        }
                    }
                    Sink::Replay(_) => {
                        if let Some(member) = self.members.get_mut(&session_id) {
                            member.state = Some(state);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(in crate::gateway) fn leave_ancestor(&mut self) {
        for member in self.members.values_mut() {
            if member.current.is_some() {
                member.current = None;
                member.position = None;
                member.state = None;
                member.state_op = None;
            }
        }
        self.pending.clear();
    }

    pub(in crate::gateway) fn sync_pending(
        &mut self,
        root: &str,
        branch: &str,
        delegations: &[dim_agent_types::PendingDelegation],
    ) {
        for delegation in delegations {
            match &delegation.delivery {
                Some(dim_agent_types::CollaborationDelivery::Ok { session_id, .. }) => {
                    self.register(
                        root,
                        branch,
                        delegation.sequence,
                        session_id,
                        &delegation.event_id,
                        delegation.request.title.clone(),
                    );
                    if let Some(member) = self.members.get_mut(session_id) {
                        member.state = Some(unknown_state());
                        member.state_op = Some(delegation.event_id.clone());
                    }
                }
                None => {
                    self.pending
                        .entry(delegation.event_id.clone())
                        .or_insert_with(|| delegation.request.title.clone());
                }
                Some(dim_agent_types::CollaborationDelivery::Error { .. }) => {}
            }
        }
    }

    pub(in crate::gateway) fn replayed_titles(&self) -> HashMap<String, Option<String>> {
        self.members
            .values()
            .filter(|member| member.announced)
            .map(|member| (member.session.clone(), member.title.clone()))
            .collect()
    }

    pub(in crate::gateway) fn record_reported(&self, reported: &mut Reported) {
        for member in self.members.values() {
            if member.announced {
                reported.insert(
                    member.session.clone(),
                    (member.state.clone(), member.title.clone()),
                );
            }
        }
    }

    pub(in crate::gateway) fn adopt(
        &mut self,
        mut snapshot: Self,
        checked_branches: &HashMap<String, u64>,
    ) -> Vec<Sent> {
        let mut sent = Vec::new();
        let existing_ids: Vec<String> = self.members.keys().cloned().collect();
        for member_id in existing_ids {
            let next = snapshot.members.remove(&member_id);
            let (report_state, title_update) = {
                let existing = self.members.get_mut(&member_id).unwrap();
                match next {
                    Some(next)
                        if next
                            .current
                            .as_deref()
                            .is_some_and(|op| self.ended.contains(op)) =>
                    {
                        (None, None)
                    }
                    Some(next) if next.current.is_some() => {
                        let same_op = existing.current == next.current;
                        existing.confirmed = true;
                        if !same_op {
                            existing.waiting = None;
                        }
                        existing.current = next.current;
                        existing.position = next.position;
                        let title = existing.set_title(next.title);
                        let state = (!same_op || existing.state.is_none())
                            .then_some(next.state)
                            .flatten();
                        if state.is_some() {
                            existing.state_op = next.state_op.or_else(|| existing.current.clone());
                        }
                        (state, title)
                    }
                    next => {
                        let latest_op =
                            existing.current.as_deref().or(existing.state_op.as_deref());
                        let snapshot_has_latest =
                            latest_op.is_none_or(|op| snapshot.ops.contains_key(op));
                        let ended_offline = matches!(
                            (&existing.current, &existing.position),
                            (Some(op), Some((branch, sequence)))
                                if checked_branches.get(branch)
                                    .is_some_and(|through| sequence <= through)
                                    && !snapshot.pending.contains_key(op)
                        );
                        if ended_offline {
                            existing.waiting = None;
                            let op = existing.current.take();
                            if let Some(op) = &op {
                                self.ended.insert(op.clone());
                            }
                            existing.state_op = op;
                            existing.position = None;
                        }
                        if !ended_offline && existing.current.is_some() {
                            (None, None)
                        } else {
                            let bare_idle = StateUpdate::Idle(v2::IdleStateUpdate::new());
                            match next {
                                Some(next) if snapshot_has_latest => {
                                    if let Some(state) = next.state {
                                        existing.state_op = next.state_op;
                                        let title = existing.set_title(next.title);
                                        let report = (ended_offline
                                            || existing.state.as_ref() != Some(&state))
                                        .then_some(state);
                                        (report, title)
                                    } else {
                                        (ended_offline.then_some(bare_idle), None)
                                    }
                                }
                                _ if ended_offline => (Some(bare_idle), None),
                                Some(next)
                                    if next.state.is_some()
                                        && !next
                                            .state_op
                                            .as_deref()
                                            .is_some_and(|op| self.ops.contains_key(op)) =>
                                {
                                    (
                                        (existing.state.as_ref() != Some(&bare_idle))
                                            .then_some(bare_idle),
                                        None,
                                    )
                                }
                                _ => (None, None),
                            }
                        }
                    }
                }
            };
            if let Some(state) = report_state {
                let was_announced = self.members[&member_id].announced;
                self.announce_if_needed(&member_id, &mut sent);
                self.report(
                    &member_id,
                    state,
                    was_announced.then_some(title_update).flatten(),
                    &mut sent,
                );
            }
        }
        for (op, member_id) in snapshot.ops {
            self.pending.remove(&op);
            self.ops.entry(op).or_insert(member_id);
        }
        for op in snapshot.ended {
            self.pending.remove(&op);
            self.ended.insert(op);
        }
        for (op, title) in snapshot.pending {
            if !self.ops.contains_key(&op) && !self.ended.contains(&op) {
                self.pending.entry(op).or_insert(title);
            }
        }
        for (member_id, next) in snapshot.members {
            let state = next.state.clone();
            self.members.insert(
                member_id.clone(),
                Member {
                    announced: false,
                    state: None,
                    ..next
                },
            );
            self.announce_if_needed(&member_id, &mut sent);
            if let Some(state) = state {
                self.report(&member_id, state, None, &mut sent);
            }
        }
        sent
    }

    pub(in crate::gateway) fn resync(
        &mut self,
        send_markers: bool,
        markers_sent: &mut HashSet<String>,
        reported: &mut Reported,
    ) -> Vec<Sent> {
        let mut sent = Vec::new();
        for member in self.members.values_mut() {
            if !reported.contains_key(&member.session) {
                let mut announce = v2::SubagentUpdate::new(member.session.clone());
                if let Some(title) = &member.title {
                    announce = announce.title(title.clone());
                }
                sent.push(Sent::Parent(Update::SubagentUpdate(announce)));
                reported.insert(member.session.clone(), (None, member.title.clone()));
            }
            member.announced = true;
            if send_markers && markers_sent.insert(member.session.clone()) {
                sent.push(Sent::Child(
                    member.session.clone(),
                    Update::ReplayComplete(v2::ReplayComplete::new()),
                ));
            }
        }
        for member in self.members.values() {
            let entry = reported.entry(member.session.clone()).or_default();
            let state_changed = member.state.is_some() && entry.0.as_ref() != member.state.as_ref();
            let title_changed = member.title.is_some() && entry.1 != member.title;
            if state_changed {
                let state = member.state.clone().unwrap();
                entry.0 = Some(state.clone());
                sent.push(Sent::Child(
                    member.session.clone(),
                    Update::StateUpdate(state.clone()),
                ));
                let mut mirror = v2::SubagentUpdate::new(member.session.clone()).state(state);
                if title_changed {
                    entry.1 = member.title.clone();
                    if let Some(title) = &member.title {
                        mirror = mirror.title(title.clone());
                    }
                }
                sent.push(Sent::Parent(Update::SubagentUpdate(mirror)));
            } else if title_changed {
                entry.1 = member.title.clone();
                if let Some(title) = &member.title {
                    sent.push(Sent::Parent(Update::SubagentUpdate(
                        v2::SubagentUpdate::new(member.session.clone()).title(title.clone()),
                    )));
                }
            }
        }
        sent
    }

    pub(in crate::gateway) fn disconnected(&mut self) -> Vec<Sent> {
        let mut sent = Vec::new();
        for member in self.members.values_mut() {
            member.confirmed = false;
            member.waiting = None;
            if member.announced
                && matches!(
                    member.state,
                    Some(StateUpdate::Running(_) | StateUpdate::RequiresAction(_))
                )
            {
                let state = unknown_state();
                member.state = Some(state.clone());
                sent.push(Sent::Child(
                    member.session.clone(),
                    Update::StateUpdate(state.clone()),
                ));
                sent.push(Sent::Parent(Update::SubagentUpdate(
                    v2::SubagentUpdate::new(member.session.clone()).state(state),
                )));
            }
        }
        sent
    }

    fn register(
        &mut self,
        root: &str,
        branch: &str,
        sequence: u64,
        session_id: &str,
        op_event_id: &str,
        title: Option<String>,
    ) -> Option<String> {
        self.pending.remove(op_event_id);
        self.ops
            .insert(op_event_id.to_owned(), session_id.to_owned());
        if let Some(member) = self.members.get_mut(session_id) {
            member.confirmed = true;
            member.current = Some(op_event_id.to_owned());
            member.position = Some((branch.to_owned(), sequence));
            let announced = member.announced;
            return member.set_title(title).filter(|_| announced);
        }
        self.members.insert(
            session_id.to_owned(),
            Member {
                session: child_id(root, session_id),
                title,
                announced: false,
                state: None,
                state_op: None,
                confirmed: true,
                waiting: None,
                current: Some(op_event_id.to_owned()),
                position: Some((branch.to_owned(), sequence)),
            },
        );
        None
    }

    fn announce_if_needed(&mut self, session_id: &str, sent: &mut Vec<Sent>) {
        self.emit_announce(session_id, None, &mut Sink::Live(sent));
    }

    fn emit_announce(&mut self, session_id: &str, title_update: Option<&str>, sink: &mut Sink<'_>) {
        let Some(member) = self.members.get_mut(session_id) else {
            return;
        };
        if !member.announced {
            let mut announce = v2::SubagentUpdate::new(member.session.clone());
            if let Some(title) = &member.title {
                announce = announce.title(title.clone());
            }
            member.announced = true;
            match sink {
                Sink::Live(sent) => sent.push(Sent::Parent(Update::SubagentUpdate(announce))),
                Sink::Replay(updates) => updates.push(Update::SubagentUpdate(announce)),
            }
        } else if let Sink::Replay(updates) = sink
            && let Some(title) = title_update
        {
            updates.push(Update::SubagentUpdate(
                v2::SubagentUpdate::new(member.session.clone()).title(title.to_owned()),
            ));
        }
    }

    fn report(
        &mut self,
        session_id: &str,
        state: StateUpdate,
        title: Option<String>,
        sent: &mut Vec<Sent>,
    ) {
        let Some(member) = self.members.get_mut(session_id) else {
            return;
        };
        member.state = Some(state.clone());
        sent.push(Sent::Child(
            member.session.clone(),
            Update::StateUpdate(state.clone()),
        ));
        let mut mirror = v2::SubagentUpdate::new(member.session.clone()).state(state);
        if let Some(title) = title {
            mirror = mirror.title(title);
        }
        sent.push(Sent::Parent(Update::SubagentUpdate(mirror)));
    }
}
