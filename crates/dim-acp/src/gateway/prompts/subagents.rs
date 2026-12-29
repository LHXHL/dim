use super::*;
use std::collections::BTreeMap;
use v2::{BackgroundSubagent, BackgroundWork, SessionUpdate as Update, StateUpdate};

#[cfg(test)]
mod tests;

pub(in crate::gateway) type Reported = HashMap<String, (Option<StateUpdate>, Option<String>)>;

pub(in crate::gateway) enum Sent {
    Parent(Update),
    Child(String, Update),
}

enum Sink<'a> {
    Live(&'a mut Vec<Sent>),
    Replay(&'a mut Vec<Update>),
    Snapshot,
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

struct Position {
    branch: String,
    sequence: u64,
    started_at: u64,
}

#[derive(Default)]
struct Request {
    position: Option<Position>,
    title: Option<String>,
}

impl Request {
    fn new(branch: &str, sequence: u64, started_at: u64, title: Option<String>) -> Self {
        Self {
            position: Some(Position {
                branch: branch.to_owned(),
                sequence,
                started_at,
            }),
            title,
        }
    }

    fn older_than(&self, other: &Self) -> bool {
        match (&self.position, &other.position) {
            (Some(a), Some(b)) if a.branch == b.branch => a.sequence < b.sequence,
            (Some(a), Some(b)) => a.started_at < b.started_at,
            (Some(_), None) => true,
            _ => false,
        }
    }
}

#[derive(Default)]
struct Member {
    session: String,
    title: Option<String>,
    announced: bool,
    state: Option<StateUpdate>,
    latest: Option<String>,
}

impl Member {
    fn advance(
        &mut self,
        ops: &HashMap<String, Request>,
        op: &str,
        state: Option<StateUpdate>,
        title: Option<String>,
        sink: &mut Sink<'_>,
    ) {
        if let Some(latest) = &self.latest {
            if latest == op {
                match (&self.state, &state) {
                    (None, _) => {}
                    (Some(StateUpdate::Idle(old)), Some(StateUpdate::Idle(new)))
                        if old.stop_reason.is_none() && new.stop_reason.is_some() => {}
                    (Some(StateUpdate::Idle(_)), _) => return,
                    (_, Some(StateUpdate::Idle(_))) => {}
                    _ => return,
                }
            } else if ops[op].older_than(&ops[latest]) {
                return;
            }
        }
        self.latest = Some(op.to_owned());
        self.state = state;
        let changed = title.is_some() && title != self.title;
        if changed {
            self.title = title;
        }
        let was_announced = self.announced;
        if !was_announced || changed {
            self.announce(sink);
        }
        if let Sink::Live(sent) = sink
            && let Some(state) = &self.state
        {
            self.report(state.clone(), was_announced && changed, sent);
        }
    }

    fn announce(&mut self, sink: &mut Sink<'_>) {
        let mut announce = v2::SubagentUpdate::new(self.session.clone());
        if let Some(title) = &self.title {
            announce = announce.title(title.clone());
        }
        match sink {
            Sink::Live(sent) if !self.announced || self.state.is_none() => {
                sent.push(Sent::Parent(Update::SubagentUpdate(announce)))
            }
            Sink::Replay(updates) => updates.push(Update::SubagentUpdate(announce)),
            Sink::Live(_) | Sink::Snapshot => return,
        }
        self.announced = true;
    }

    fn report(&self, state: StateUpdate, include_title: bool, sent: &mut Vec<Sent>) {
        sent.push(Sent::Child(
            self.session.clone(),
            Update::StateUpdate(state.clone()),
        ));
        let mut mirror = v2::SubagentUpdate::new(self.session.clone()).state(state);
        if include_title && let Some(title) = &self.title {
            mirror = mirror.title(title.clone());
        }
        sent.push(Sent::Parent(Update::SubagentUpdate(mirror)));
    }
}

#[derive(Default)]
pub(in crate::gateway) struct Subagents {
    pending: HashMap<String, Request>,
    ops: HashMap<String, Request>,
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
        session_id: &str,
        delegation_id: &str,
        sent: &mut Vec<Sent>,
    ) -> String {
        if !self.ops.contains_key(delegation_id) {
            self.pending.entry(delegation_id.to_owned()).or_default();
        }
        self.register(root, session_id, delegation_id, None, &mut Sink::Live(sent));
        let member = self.members.get_mut(session_id).unwrap();
        if !member.announced {
            member.announce(&mut Sink::Live(sent));
        }
        member.session.clone()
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
        let op = match &event.content {
            EventContent::CollaborationDelivered(data) => &data.op_event_id,
            EventContent::CollaborationResult(data) => &data.request_event_id,
            _ => return,
        };
        if self.ops.contains_key(op) || self.pending.contains_key(op) {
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

    fn remember(&mut self, op: &str, request: Request) {
        if let Some(known) = self.ops.get_mut(op) {
            if known.position.is_none() {
                *known = request;
            }
        } else if !self.ended.contains(op) {
            self.pending.insert(op.to_owned(), request);
        }
    }

    fn register(
        &mut self,
        root: &str,
        session_id: &str,
        op: &str,
        state: Option<StateUpdate>,
        sink: &mut Sink<'_>,
    ) {
        if let Some(request) = self.pending.remove(op) {
            self.ops.insert(op.to_owned(), request);
        }
        let Some(request) = self.ops.get(op) else {
            return;
        };
        if self.ended.contains(op)
            && state.is_some()
            && !matches!(state, Some(StateUpdate::Idle(_)))
        {
            return;
        }
        let member = self
            .members
            .entry(session_id.to_owned())
            .or_insert_with(|| Member {
                session: child_id(root, session_id),
                ..Member::default()
            });
        member.advance(&self.ops, op, state, request.title.clone(), sink);
    }

    fn apply_event(&mut self, root: &str, branch: &str, event: &Event, sink: &mut Sink<'_>) {
        match &event.content {
            EventContent::CollaborationRequest(data) => self.remember(
                &event.id,
                Request::new(branch, event.sequence, event.create_at, data.title.clone()),
            ),
            EventContent::CollaborationDelivered(data) => match &data.delivery {
                dim_agent_types::CollaborationDelivery::Ok { session_id, .. } => {
                    let state = match sink {
                        Sink::Live(_) => StateUpdate::Running(v2::RunningStateUpdate::new()),
                        _ => unknown_state(),
                    };
                    self.register(root, session_id, &data.op_event_id, Some(state), sink);
                }
                dim_agent_types::CollaborationDelivery::Error { .. } => {
                    self.pending.remove(&data.op_event_id);
                }
            },
            EventContent::CollaborationResult(data) => {
                self.ended.insert(data.request_event_id.clone());
                self.register(
                    root,
                    &data.session_id,
                    &data.request_event_id,
                    Some(outcome_state(&data.outcome)),
                    sink,
                );
            }
            _ => {}
        }
    }

    pub(in crate::gateway) fn leave_ancestor(&mut self) {
        for member in self.members.values_mut() {
            if !matches!(member.state, Some(StateUpdate::Idle(_))) {
                member.latest = None;
                member.state = None;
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
            if matches!(
                delegation.delivery,
                Some(dim_agent_types::CollaborationDelivery::Error { .. })
            ) {
                continue;
            }
            self.remember(
                &delegation.event_id,
                Request::new(
                    branch,
                    delegation.sequence,
                    delegation.started_at,
                    delegation.request.title.clone(),
                ),
            );
            if let Some(dim_agent_types::CollaborationDelivery::Ok { session_id, .. }) =
                &delegation.delivery
            {
                self.register(
                    root,
                    session_id,
                    &delegation.event_id,
                    Some(unknown_state()),
                    &mut Sink::Snapshot,
                );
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
        snapshot: Self,
        checked_branches: &HashMap<String, u64>,
    ) -> Vec<Sent> {
        let mut sent = Vec::new();
        for (op, request) in snapshot.ops {
            self.pending.remove(&op);
            self.ops.insert(op, request);
        }
        for op in snapshot.ended {
            self.pending.remove(&op);
            self.ended.insert(op);
        }
        for (id, next) in &snapshot.members {
            let member = self.members.entry(id.clone()).or_insert_with(|| Member {
                session: next.session.clone(),
                ..Member::default()
            });
            if let Some(op) = &next.latest {
                if !self.ended.contains(op) || matches!(next.state, Some(StateUpdate::Idle(_))) {
                    member.advance(
                        &self.ops,
                        op,
                        next.state.clone(),
                        next.title.clone(),
                        &mut Sink::Live(&mut sent),
                    );
                }
            } else if !member.announced {
                member.title = next.title.clone();
                member.announce(&mut Sink::Live(&mut sent));
            }
        }
        for (id, member) in &mut self.members {
            let Some(op) = &member.latest else { continue };
            if !matches!(member.state, Some(StateUpdate::Idle(_)))
                && let Some(position) = &self.ops[op].position
                && checked_branches
                    .get(&position.branch)
                    .is_some_and(|through| position.sequence <= *through)
                && !snapshot.pending.contains_key(op)
                && snapshot
                    .members
                    .get(id)
                    .and_then(|next| next.latest.as_ref())
                    != Some(op)
            {
                self.ended.insert(op.clone());
                let state = StateUpdate::Idle(v2::IdleStateUpdate::new());
                member.state = Some(state.clone());
                if !member.announced {
                    member.announce(&mut Sink::Live(&mut sent));
                }
                member.report(state, false, &mut sent);
            }
        }
        for (op, request) in snapshot.pending {
            self.remember(&op, request);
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
                if title_changed {
                    entry.1 = member.title.clone();
                }
                member.report(state, title_changed, &mut sent);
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
            if member.announced
                && matches!(
                    member.state,
                    Some(StateUpdate::Running(_) | StateUpdate::RequiresAction(_))
                )
            {
                let state = unknown_state();
                member.state = Some(state.clone());
                member.report(state, false, &mut sent);
            }
        }
        sent
    }
}
