use dim_agent_types::{GoalRead, GoalViewStatus, InputBlock, InputMode};
use dim_client::wire::{Event, EventContent};

#[derive(Default)]
pub(crate) struct State {
    pub read: Option<GoalRead>,
    pub dirty: u64,
    pub reading: bool,
    pub retry: bool,
}

#[derive(Default)]
pub(crate) struct Run {
    pub sequence: Option<u64>,
    pub pending: Option<String>,
    pub stopped: bool,
    pub driving: bool,
}

impl Run {
    pub fn can_cancel(&self, through: u64) -> bool {
        let ready = self
            .sequence
            .is_some_and(|at| !self.driving || through >= at);
        ready && !self.stopped
    }

    pub fn finished(&self, state: &State, cancelled: bool) -> bool {
        if cancelled {
            return self.stopped;
        }
        let Some(read) = &state.read else {
            return false;
        };
        let active = matches!(&read.goal, Some(g) if g.status == GoalViewStatus::Active);
        self.sequence.is_some() && !state.stale() && (!self.driving || !active)
    }
}

impl State {
    pub fn adopt(&mut self, read: GoalRead) -> bool {
        self.retry = false;
        if matches!(&self.read, Some(old) if old.through > read.through) {
            return false;
        }
        let changed = self.read.as_ref().is_none_or(|old| old.goal != read.goal);
        self.read = Some(read);
        changed
    }

    pub fn stale(&self) -> bool {
        self.dirty > self.read.as_ref().map_or(0, |read| read.through)
    }

    pub fn event(&mut self, event: &Event, run: Option<&mut Run>) {
        match &event.content {
            EventContent::Input(data) if data.blocks.iter().any(marked) => {
                if let Some(run) = run.filter(|_| data.effective_mode() == InputMode::Queue) {
                    run.pending = Some(event.id.clone());
                }
            }
            EventContent::InputConsumed(data) => {
                if let Some(run) = run {
                    run.pending.take_if(|id| *id == data.input_id);
                }
                return;
            }
            EventContent::TurnEnd(_) if run.is_some() => {}
            EventContent::InputDeleted(_) => {}
            _ => return,
        }
        self.dirty = self.dirty.max(event.sequence);
    }
}

fn marked(InputBlock::Raw { key, text, .. }: &InputBlock) -> bool {
    key.as_deref().is_some_and(|key| key.starts_with("goal:")) || text.starts_with("<dim-goal ")
}
