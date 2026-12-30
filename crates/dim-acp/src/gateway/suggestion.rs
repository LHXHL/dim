use self::{State::*, Update::*};
use super::{Error, Gateway, Slot, Work, encode_native};
use agent_client_protocol::schema::ProtocolVersion;
use dim_agent_types::GoalViewStatus;
use serde::Serialize;

const REQUEST: &str = "session.suggestion.request";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    pub(super) session_id: String,
    pub(super) turn_id: String,
}

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Asking(String, Option<String>),
    Accepted(String),
    Shown(String),
}

pub(super) enum Update {
    Offer(String),
    Cleared,
    Reply(bool),
}

impl State {
    pub(super) fn clear(&mut self) -> Option<String> {
        match std::mem::take(self) {
            Self::Shown(turn) => Some(turn),
            _ => None,
        }
    }
}

impl Gateway {
    pub(super) fn clear_suggestion(&mut self, id: &str) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if let Some(turn) = session.suggestion.clear() {
            self.outbox.suggestion(&self.cx, id, &turn, None)?;
        }
        Ok(())
    }

    pub(super) fn suggest(&mut self, id: &str, turn: String, generation: u64) -> Result<(), Error> {
        let goals = self.goals();
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if !self.declarations.suggestions
            || !session.config.methods.contains(REQUEST)
            || self.rpc.generation() != generation
            || session.prompt.is_some()
            || session.projection.turn.is_some()
            || session.removal.is_some()
            || session.questions.calls().next().is_some()
            || self.interactions.values().any(|i| i.session == id)
            || (self.protocol == ProtocolVersion::V2
                && (session.active_v2()
                    || session.v2.has_pending()
                    || session.v2.switching.is_some()
                    || self.resumes.contains_key(id)
                    || session.config_delivery != super::resume::ConfigDelivery::Live))
        {
            return Ok(());
        }
        if goals
            && session.config.methods.contains("session.goal.get")
            && (session.goal.read.is_none() || session.goal.stale())
        {
            if session.goal.reading.is_none() {
                session.goal.dirty = session.goal.dirty.max(session.projection.through);
                self.goal_read(id, None)?;
            }
            return Ok(());
        }
        let goal = session.goal.read.as_ref().and_then(|r| r.goal.as_ref());
        if matches!(goal, Some(g) if g.status == GoalViewStatus::Active) {
            return Ok(());
        }
        session.suggestion = Asking(turn.clone(), None);
        let request = Request {
            session_id: id.to_owned(),
            turn_id: turn,
        };
        let params = encode_native(&request)?;
        let rpc = self.rpc.clone();
        self.spawn_generation(generation, async move {
            let accepted = rpc.generation() == generation
                && matches!(rpc.call(REQUEST, params).await, Ok(r) if r["accepted"] == true);
            Work::Suggestion(request, accepted)
        });
        Ok(())
    }

    pub(super) fn suggestion(&mut self, id: &str, turn: &str, update: Update) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if self.protocol == ProtocolVersion::V2
            && !matches!(update, Cleared)
            && (session.v2.switching.is_some()
                || self.resumes.contains_key(id)
                || session.config_delivery != super::resume::ConfigDelivery::Live)
        {
            return Ok(());
        }
        let state = &mut session.suggestion;
        let text = match (&mut *state, update) {
            (Asking(t, pending), Offer(text)) if t == turn => {
                pending.get_or_insert(text);
                return Ok(());
            }
            (Asking(t, None), Reply(true)) if t == turn => {
                *state = Accepted(t.clone());
                return Ok(());
            }
            (Asking(t, Some(text)), Reply(true)) if t == turn => Some(std::mem::take(text)),
            (Accepted(t), Offer(text)) if t == turn => Some(text),
            (Shown(t), Cleared) if t == turn => None,
            (Asking(t, _), Reply(false) | Cleared) | (Accepted(t), Cleared) if t == turn => {
                *state = Idle;
                return Ok(());
            }
            _ => return Ok(()),
        };
        *state = text.as_ref().map_or(Idle, |_| Shown(turn.to_owned()));
        self.outbox.suggestion(&self.cx, id, turn, text)
    }
}
