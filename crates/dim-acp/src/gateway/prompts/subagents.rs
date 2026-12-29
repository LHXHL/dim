use super::*;
use std::collections::BTreeMap;
use v2::{BackgroundSubagent, BackgroundWork, SessionUpdate as Update, StateUpdate};

pub(in crate::gateway) enum Sent {
    Parent(Update),
    Child(String, Update),
}

pub(in crate::gateway) fn child_id(root: &str, member: &str) -> String {
    json!(["subagent", root, member]).to_string()
}

struct Member {
    session: String,
    title: Option<String>,
    announced: bool,
    state: Option<StateUpdate>,
    current: Option<String>,
}

#[derive(Default)]
pub(in crate::gateway) struct Subagents {
    pending: HashMap<String, Option<String>>,
    ops: HashMap<String, String>,
    members: BTreeMap<String, Member>,
}

impl Subagents {
    pub(in crate::gateway) fn background(&self) -> Vec<BackgroundWork> {
        self.members
            .values()
            .filter(|member| {
                matches!(
                    member.state,
                    Some(StateUpdate::Running(_) | StateUpdate::RequiresAction(_))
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
        if let Some(member) = self.members.get(session_id)
            && member.announced
        {
            return member.session.clone();
        }
        let title = self.pending.remove(delegation_id).flatten();
        self.register(root, session_id, delegation_id, title);
        self.announce_if_needed(session_id, sent);
        self.members[session_id].session.clone()
    }

    pub(in crate::gateway) fn event(&mut self, root: &str, event: &Event, sent: &mut Vec<Sent>) {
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
                    let title_update = self.register(root, session_id, &data.op_event_id, title);
                    self.announce_if_needed(session_id, sent);
                    let running = StateUpdate::Running(v2::RunningStateUpdate::new());
                    self.report(session_id, running, title_update, sent);
                }
                dim_agent_types::CollaborationDelivery::Error { .. } => {
                    self.pending.remove(&data.op_event_id);
                }
            },
            EventContent::CollaborationResult(data) => {
                let (session_id, title_update) =
                    if let Some(member_id) = self.ops.get(&data.request_event_id) {
                        (member_id.clone(), None)
                    } else if let Some(title) = self.pending.remove(&data.request_event_id) {
                        let title_update =
                            self.register(root, &data.session_id, &data.request_event_id, title);
                        self.announce_if_needed(&data.session_id, sent);
                        (data.session_id.clone(), title_update)
                    } else {
                        return;
                    };
                if self
                    .members
                    .get(&session_id)
                    .is_none_or(|member| member.current.as_deref() != Some(&data.request_event_id))
                {
                    return;
                }
                let state = match &data.outcome {
                    dim_agent_types::CollaborationOutcome::Completed => StateUpdate::Idle(
                        v2::IdleStateUpdate::new().stop_reason(v2::StopReason::EndTurn),
                    ),
                    dim_agent_types::CollaborationOutcome::Failed { reason } => {
                        let error = v2::Error::new(-32603, reason.clone());
                        StateUpdate::Idle(v2::IdleStateUpdate::new().stop_reason(
                            v2::StopReason::Error(v2::ErrorStopReason::new().error(error)),
                        ))
                    }
                    dim_agent_types::CollaborationOutcome::Cancelled { .. } => StateUpdate::Idle(
                        v2::IdleStateUpdate::new().stop_reason(v2::StopReason::Cancelled),
                    ),
                };
                if let Some(member) = self.members.get_mut(&session_id) {
                    member.current = None;
                }
                self.report(&session_id, state, title_update, sent);
            }
            _ => {}
        }
    }

    fn register(
        &mut self,
        root: &str,
        session_id: &str,
        op_event_id: &str,
        title: Option<String>,
    ) -> Option<String> {
        self.ops
            .insert(op_event_id.to_owned(), session_id.to_owned());
        if let Some(member) = self.members.get_mut(session_id) {
            member.current = Some(op_event_id.to_owned());
            if let Some(next) = title
                && member.title.as_deref() != Some(next.as_str())
            {
                member.title = Some(next.clone());
                return member.announced.then_some(next);
            }
            return None;
        }
        self.members.insert(
            session_id.to_owned(),
            Member {
                session: child_id(root, session_id),
                title,
                announced: false,
                state: None,
                current: Some(op_event_id.to_owned()),
            },
        );
        None
    }

    fn announce_if_needed(&mut self, session_id: &str, sent: &mut Vec<Sent>) {
        let Some(member) = self.members.get_mut(session_id) else {
            return;
        };
        if member.announced {
            return;
        }
        let mut announce = v2::SubagentUpdate::new(member.session.clone());
        if let Some(title) = &member.title {
            announce = announce.title(title.clone());
        }
        member.announced = true;
        sent.push(Sent::Parent(Update::SubagentUpdate(announce)));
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
