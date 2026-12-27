use dim_agent_types::{GoalRead, GoalViewStatus, InputBlock, InputMode};
use dim_client::wire::{Event, EventContent};

#[derive(Default)]
pub(crate) struct State {
    pub read: Option<GoalRead>,
    pub dirty: u64,
    pub floor: u64,
    pub owner: u64,
    pub reading: Option<u64>,
    pub retry: bool,
}

#[derive(Default)]
pub(crate) struct Run {
    pub sequence: Option<u64>,
    pub pending: Vec<String>,
    pub turn: Option<String>,
    pub check: Option<u64>,
    pub stopped: bool,
    pub driving: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Cancel {
    Pause,
    Stop,
    Finish,
}

impl Run {
    pub fn cancel(&self, through: u64, turn: Option<&str>) -> Option<Cancel> {
        let at = self.sequence?;
        if !self.driving {
            return Some(Cancel::Finish);
        }
        if through < self.check.unwrap_or(at) {
            return None;
        }
        let own = turn.is_some() && turn == self.turn.as_deref();
        if self.stopped {
            return (!own).then_some(Cancel::Finish);
        }
        Some(match (own, self.check, turn) {
            (false, None, _) => Cancel::Pause,
            (false, Some(_), Some(_)) => Cancel::Finish,
            _ => Cancel::Stop,
        })
    }

    pub fn finished(&self, state: &State) -> bool {
        let Some(read) = &state.read else {
            return false;
        };
        let active = matches!(&read.goal, Some(g) if g.status == GoalViewStatus::Active);
        self.sequence.is_some() && !state.stale() && (!self.driving || !active)
    }
}

impl State {
    pub fn new(owner: u64) -> Self {
        Self {
            owner,
            ..Self::default()
        }
    }

    pub fn adopt(&mut self, read: GoalRead) -> bool {
        self.retry = false;
        if read.through < self.floor {
            return false;
        }
        self.floor = read.through;
        let changed = self.read.as_ref().is_none_or(|old| old.goal != read.goal);
        self.read = Some(read);
        changed
    }

    pub fn stale(&self) -> bool {
        self.dirty > self.read.as_ref().map_or(0, |read| read.through)
    }

    pub fn event(&mut self, event: &Event, run: Option<&mut Run>, turn: Option<&str>) {
        match (&event.content, run) {
            (EventContent::Input(data), run) if data.blocks.iter().any(marked) => {
                if let Some(run) = run.filter(|_| data.effective_mode() == InputMode::Queue) {
                    run.pending.push(event.id.clone());
                }
            }
            (EventContent::InputConsumed(data), Some(run)) => {
                if let Some(i) = run.pending.iter().position(|id| *id == data.input_id) {
                    run.pending.remove(i);
                    run.turn = turn.map(str::to_owned);
                }
                return;
            }
            (EventContent::TurnEnd(_), Some(run)) => run.turn = None,
            (EventContent::InputDeleted(data), run) => {
                if let Some(run) = run {
                    run.pending.retain(|id| *id != data.input_id);
                }
            }
            _ => return,
        }
        self.dirty = self.dirty.max(event.sequence);
    }
}

fn marked(InputBlock::Raw { key, text, .. }: &InputBlock) -> bool {
    key.as_deref().is_some_and(|key| key.starts_with("goal:")) || text.starts_with("<dim-goal ")
}
