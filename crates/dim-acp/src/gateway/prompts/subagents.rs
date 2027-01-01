use super::*;
use std::collections::BTreeMap;
use v2::{BackgroundSubagent, BackgroundWork, SessionUpdate as Update, StateUpdate};

#[cfg(test)]
mod tests;

pub(in crate::gateway) const CANCEL: &str = "session.collaboration.cancel.requestEventId";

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

#[derive(Default)]
struct Op {
    branch: String,
    title: Option<String>,
    member: Option<String>,
    request: Option<(u64, u64)>,
    delivery: Option<(u64, u64)>,
    result: Option<(u64, u64)>,
    outcome: Option<StateUpdate>,
    pending: bool,
    live: bool,
    assignment: Option<Arc<str>>,
    confirmed: bool,
    ended: bool,
    stale: bool,
}

impl Op {
    fn merge(&mut self, other: Self) {
        self.branch = other.branch;
        self.title = other.title.or(self.title.take());
        self.member = other.member.or(self.member.take());
        self.request = self.request.or(other.request);
        self.delivery = self.delivery.or(other.delivery);
        self.result = self.result.or(other.result);
        self.outcome = self.outcome.take().or(other.outcome);
        self.pending = other.pending;
        if self.ended || other.ended {
            self.end();
        } else {
            self.live |= other.live;
            self.assignment = self.assignment.take().or(other.assignment);
            self.confirmed |= other.confirmed;
        }
        self.stale &= !other.pending;
    }

    fn delivered(&mut self, id: &str) {
        self.assignment.get_or_insert_with(|| Arc::from(id));
        self.confirmed = true;
    }

    fn end(&mut self) {
        self.ended = true;
        self.live = false;
        self.assignment = None;
        self.confirmed = false;
    }

    fn interval(&self) -> Option<(u64, u64)> {
        Some((
            self.delivery.or(self.result)?.1,
            self.result.or(self.delivery)?.1,
        ))
    }

    fn strictly_older(&self, other: &Self) -> bool {
        let superseded = (self.ended || self.stale) && !other.ended && !other.stale;
        if self.branch == other.branch {
            return match (
                self.result.or(self.delivery),
                other.result.or(other.delivery),
            ) {
                (Some(a), Some(b)) => a.0 < b.0,
                _ => self
                    .request
                    .zip(other.request)
                    .map_or(superseded, |(a, b)| a.0 < b.0),
            };
        }
        match (self.interval(), other.interval()) {
            (Some(a), Some(b)) => a < b,
            (Some((start, _)), None) => other.request.is_some_and(|(_, at)| start < at),
            (None, Some((start, _))) => {
                self.request.is_none_or(|(_, at)| at <= start)
                    && (self.ended || self.stale)
                    && !other.ended
            }
            (None, None) => superseded,
        }
    }
}

#[derive(Default)]
struct Member {
    session: String,
    title: Option<String>,
    announced: bool,
    state: Option<StateUpdate>,
    candidates: Vec<String>,
    cancel: Option<Arc<str>>,
}

impl Member {
    fn reconcile(
        &mut self,
        ops: &HashMap<String, Op>,
        incoming: &[String],
        snapshot: bool,
        cancel_supported: bool,
        sink: &mut Sink<'_>,
    ) {
        let previous = std::mem::take(&mut self.candidates);
        let active = snapshot && incoming.iter().any(|id| ops[id].pending && !ops[id].ended);
        for id in previous.iter().filter(|_| !active).chain(incoming) {
            let op = &ops[id];
            if self
                .candidates
                .iter()
                .any(|other| other == id || op.strictly_older(&ops[other]))
            {
                continue;
            }
            self.candidates
                .retain(|other| !ops[other].strictly_older(op));
            self.candidates.push(id.clone());
        }
        let single = match self.candidates.as_slice() {
            [] => return,
            [id] => Some(&ops[id]),
            ids => ids
                .iter()
                .find(|id| {
                    let op = &ops[*id];
                    !op.ended
                        && op.interval().is_some()
                        && ids.iter().all(|other| {
                            other == *id
                                || ops[other].ended && ops[other].interval() == op.interval()
                        })
                })
                .map(|id| &ops[id]),
        };
        let cancel = single
            .filter(|op| {
                cancel_supported
                    && op.confirmed
                    && !op.ended
                    && !ops.values().any(|other| {
                        other.member == op.member
                            && other.confirmed
                            && !other.ended
                            && other.assignment != op.assignment
                    })
            })
            .and_then(|op| op.assignment.clone());
        let cancel_changed = self.cancel.is_some() != cancel.is_some();
        self.cancel = cancel;
        let state = if self.candidates.iter().all(|id| ops[id].ended) {
            Some(
                single
                    .and_then(|op| op.outcome.clone())
                    .unwrap_or_else(|| StateUpdate::Idle(v2::IdleStateUpdate::new())),
            )
        } else if single.is_some_and(|op| op.live) {
            Some(StateUpdate::Running(v2::RunningStateUpdate::new()))
        } else if self.state.is_none()
            && single.is_some_and(|op| op.delivery.is_none() && !op.pending)
        {
            None
        } else {
            Some(unknown_state())
        };
        let title = single.and_then(|op| op.title.clone());
        let state_changed = self.state != state;
        self.state = state;
        let changed = title.is_some() && title != self.title;
        if changed {
            self.title = title;
        }
        let was_announced = self.announced;
        if !was_announced || changed {
            self.announce(sink);
        }
        if let Sink::Live(sent) = sink {
            if (state_changed || changed)
                && let Some(state) = &self.state
            {
                self.report(
                    state.clone(),
                    was_announced && changed,
                    cancel_changed,
                    sent,
                );
            } else if cancel_changed {
                sent.push(Sent::Parent(Update::SubagentUpdate(
                    v2::SubagentUpdate::new(self.session.clone()).capabilities(self.capabilities()),
                )));
            }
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

    fn capabilities(&self) -> v2::SubagentSessionCapabilities {
        v2::SubagentSessionCapabilities::new().cancel(
            self.cancel
                .as_ref()
                .map(|_| v2::SessionCancelCapabilities::new()),
        )
    }

    fn report(&self, state: StateUpdate, include_title: bool, revoke: bool, sent: &mut Vec<Sent>) {
        sent.push(Sent::Child(
            self.session.clone(),
            Update::StateUpdate(state.clone()),
        ));
        let mut mirror = v2::SubagentUpdate::new(self.session.clone()).state(state);
        if self.cancel.is_some() || revoke {
            mirror = mirror.capabilities(self.capabilities());
        }
        if include_title && let Some(title) = &self.title {
            mirror = mirror.title(title.clone());
        }
        sent.push(Sent::Parent(Update::SubagentUpdate(mirror)));
    }
}

#[derive(Default)]
pub(in crate::gateway) struct Subagents {
    pub(in crate::gateway) cancel_supported: bool,
    ops: HashMap<String, Op>,
    members: BTreeMap<String, Member>,
}

impl Subagents {
    pub(in crate::gateway) fn previous_members(&self) -> HashMap<String, Option<String>> {
        self.members
            .iter()
            .filter(|(_, m)| m.announced)
            .map(|(id, m)| (id.clone(), m.title.clone()))
            .collect()
    }

    pub(in crate::gateway) fn include_previous(
        &mut self,
        root: &str,
        previous: HashMap<String, Option<String>>,
    ) {
        for (id, title) in previous {
            self.members.entry(id).or_insert_with_key(|id| Member {
                session: child_id(root, id),
                title,
                ..Member::default()
            });
        }
    }

    pub(in crate::gateway) fn member_ids(&self) -> impl Iterator<Item = &String> {
        self.members.keys()
    }

    pub(in crate::gateway) fn announce_pending(
        &mut self,
        replayed: &mut HashMap<String, Option<String>>,
    ) -> Vec<Update> {
        let mut updates = Vec::new();
        for member in self.members.values_mut().filter(|m| !m.announced) {
            member.announce(&mut Sink::Replay(&mut updates));
            replayed.insert(member.session.clone(), member.title.clone());
        }
        updates
    }

    pub(in crate::gateway) fn announced(&self) -> impl Iterator<Item = (&String, &String)> {
        self.members
            .iter()
            .filter(|(_, m)| m.announced)
            .map(|(id, m)| (id, &m.session))
    }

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
        branch: &str,
        sent: &mut Vec<Sent>,
    ) -> String {
        let op = self.op(branch, delegation_id);
        if !op.ended {
            op.member = Some(session_id.to_owned());
            op.stale = false;
            self.register(root, delegation_id, &mut Sink::Live(sent));
        }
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
            EventContent::CollaborationRequest(_) => &event.id,
            EventContent::CollaborationDelivered(data) => &data.op_event_id,
            EventContent::CollaborationResult(data) => &data.request_event_id,
            _ => return,
        };
        if self.ops.contains_key(op) {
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

    fn op(&mut self, branch: &str, id: &str) -> &mut Op {
        self.ops.entry(id.to_owned()).or_insert_with(|| Op {
            branch: branch.to_owned(),
            ..Op::default()
        })
    }

    fn register(&mut self, root: &str, id: &str, sink: &mut Sink<'_>) {
        let (key, op) = self.ops.get_key_value(id).unwrap();
        let Some(session_id) = &op.member else { return };
        let member = self
            .members
            .entry(session_id.to_owned())
            .or_insert_with(|| Member {
                session: child_id(root, session_id),
                ..Member::default()
            });
        member.reconcile(
            &self.ops,
            std::slice::from_ref(key),
            matches!(sink, Sink::Snapshot),
            self.cancel_supported,
            sink,
        );
    }

    pub(in crate::gateway) fn remember_request(&mut self, branch: &str, event: &Event) {
        if let EventContent::CollaborationRequest(data) = &event.content {
            let op = self.op(branch, &event.id);
            op.request = Some((event.sequence, event.create_at));
            op.title = data.title.clone();
        }
    }

    fn apply_event(&mut self, root: &str, branch: &str, event: &Event, sink: &mut Sink<'_>) {
        let position = Some((event.sequence, event.create_at));
        let id = match &event.content {
            EventContent::CollaborationRequest(_) => {
                self.remember_request(branch, event);
                &event.id
            }
            EventContent::CollaborationDelivered(data) => {
                let dim_agent_types::CollaborationDelivery::Ok { session_id, .. } = &data.delivery
                else {
                    self.ops.remove(&data.op_event_id);
                    return;
                };
                let Some(op) = self.ops.get_mut(&data.op_event_id) else {
                    return;
                };
                if op.delivery.is_none() && !op.ended && matches!(sink, Sink::Live(_)) {
                    op.live = true;
                    op.delivered(&data.op_event_id);
                }
                op.delivery = op.delivery.or(position);
                op.member = Some(session_id.clone());
                &data.op_event_id
            }
            EventContent::CollaborationResult(data) => {
                let op = self.op(branch, &data.request_event_id);
                op.result = op.result.or(position);
                op.member = Some(data.session_id.clone());
                op.end();
                op.outcome
                    .get_or_insert_with(|| outcome_state(&data.outcome));
                &data.request_event_id
            }
            _ => return,
        };
        self.register(root, id, sink);
    }

    pub(in crate::gateway) fn leave_ancestor(&mut self) {
        self.ops.retain(|_, op| op.ended);
        for member in self.members.values_mut() {
            member.candidates.retain(|id| self.ops.contains_key(id));
            member.state = None;
            member.reconcile(
                &self.ops,
                &[],
                false,
                self.cancel_supported,
                &mut Sink::Snapshot,
            );
        }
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
            let op = self.op(branch, &delegation.event_id);
            op.request = Some((delegation.sequence, delegation.started_at));
            op.title = delegation.request.title.clone();
            op.pending = true;
            if let Some(dim_agent_types::CollaborationDelivery::Ok { session_id, .. }) =
                &delegation.delivery
            {
                op.member = Some(session_id.clone());
                op.delivered(&delegation.event_id);
            }
            self.register(root, &delegation.event_id, &mut Sink::Snapshot);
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
        for op in self.ops.values_mut() {
            op.pending = false;
        }
        for (id, op) in snapshot.ops {
            self.ops.entry(id).or_default().merge(op);
        }
        for op in self.ops.values_mut() {
            if !op.ended
                && op.member.is_some()
                && !op.pending
                && checked_branches.get(&op.branch).is_some_and(|through| {
                    op.result
                        .or(op.delivery)
                        .or(op.request)
                        .is_none_or(|(seq, _)| seq <= *through)
                })
            {
                op.end();
            }
        }
        for (id, next) in &snapshot.members {
            self.members.entry(id.clone()).or_insert_with(|| Member {
                session: next.session.clone(),
                ..Member::default()
            });
        }
        for (id, member) in &mut self.members {
            let incoming = snapshot
                .members
                .get(id)
                .map_or(&[][..], |next| next.candidates.as_slice());
            member.reconcile(
                &self.ops,
                incoming,
                true,
                self.cancel_supported,
                &mut Sink::Live(&mut sent),
            );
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
            member.cancel = None;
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
                member.report(state, title_changed, false, &mut sent);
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
        self.cancel_supported = false;
        for op in self.ops.values_mut() {
            op.confirmed = false;
            op.live = false;
            op.stale = !op.ended && op.interval().is_none();
        }
        self.reconcile_members()
    }

    pub(in crate::gateway) fn settled(&mut self, branch: &str, supported: bool) -> Vec<Sent> {
        self.cancel_supported = supported;
        for op in self.ops.values_mut() {
            if op.branch == branch && op.assignment.is_some() {
                op.confirmed = true;
            }
        }
        self.reconcile_members()
    }

    fn reconcile_members(&mut self) -> Vec<Sent> {
        let mut sent = Vec::new();
        for member in self.members.values_mut() {
            member.reconcile(
                &self.ops,
                &[],
                false,
                self.cancel_supported,
                &mut Sink::Live(&mut sent),
            );
        }
        sent
    }
}

impl Gateway {
    pub(in crate::gateway) fn cancel_child(&self, child: String) -> Result<(), Error> {
        let mut rpc = self.rpc.clone();
        if self.recovering || rpc.pin_connection().is_err() || !rpc.supports(CANCEL) {
            return Ok(());
        }
        for (root, slot) in &self.sessions {
            let Slot::Ready(s) = slot else { continue };
            let Some((member_id, member)) =
                s.v2.subagents
                    .members
                    .iter()
                    .find(|(_, m)| m.announced && m.session == child)
            else {
                continue;
            };
            let Some(request) = member.cancel.as_ref() else {
                continue;
            };
            if s.removal.is_some()
                || s.archive_check.is_some()
                || self.closing.contains_key(root)
                || self.resumes.contains_key(root)
            {
                return Ok(());
            }
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct Cancel<'a> {
                session_id: &'a str,
                branch_id: &'a str,
                member_session_id: &'a str,
                request_event_id: &'a str,
            }
            let args = encode_native(Cancel {
                session_id: root,
                branch_id: &s.v2.subagents.ops[request.as_ref()].branch,
                member_session_id: member_id,
                request_event_id: request,
            })?;
            let request = Arc::downgrade(request);
            let root = root.clone();
            self.spawn_generation(rpc.generation(), async move {
                let result = resume::step(rpc.call("session.collaboration.cancel", args))
                    .await
                    .map(drop);
                Work::ChildCancel(root, child, request, result)
            });
            break;
        }
        Ok(())
    }
}
