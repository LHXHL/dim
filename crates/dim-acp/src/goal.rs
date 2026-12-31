use dim_agent_types::{GoalRead, GoalRun, GoalViewStatus, InputBlock, InputMode, TurnOutcome};
use dim_client::wire::{Event, EventContent, TurnRead};

#[derive(Default)]
pub(crate) struct State {
    pub read: Option<GoalRead>,
    pub dirty: u64,
    pub floor: u64,
    pub owner: u64,
    pub reading: Option<Reading>,
    pub retry: bool,
}

pub(crate) struct Reading {
    pub token: u64,
    pub at: u64,
    pub run: Option<u64>,
}

pub(crate) struct Observation {
    pub through: u64,
    pub status: GoalRun,
    pub outcome: Option<TurnOutcome>,
}

#[derive(Default)]
pub(crate) struct Run {
    pub observation: Option<Observation>,
    pub retry: bool,
    pub sequence: Option<u64>,
    trigger: u64,
    inputs: std::collections::HashMap<String, (u64, Input)>,
    pub turn: Option<String>,
    ended: Option<(String, u64)>,
    pub paused: Option<u64>,
    stopped: Option<Option<String>>,
    unconsumed_start: Option<u64>,
    pub recovered: bool,
    pub driving: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    Queued,
    Withdrawing,
    StartingTurn,
    InterruptedStart,
    AppliedDuringTurn,
    Interrupting,
    Interrupted,
    Consumed,
}

impl Input {
    pub(crate) fn applied(turn: Option<&str>) -> Self {
        if turn.is_some() {
            Self::AppliedDuringTurn
        } else {
            Self::StartingTurn
        }
    }
}

pub(crate) fn stops_turn(
    consumed_turn: Option<&str>,
    current_turn: Option<&str>,
    starting: bool,
) -> bool {
    current_turn.is_some() && consumed_turn == current_turn || starting
}

#[derive(PartialEq)]
pub(crate) enum CancelScope {
    Branch,
    Turn,
    Run,
}

pub(crate) enum Cancel {
    Pause(Option<u64>),
    Withdraw(String),
    StopBranch,
    StopTurn(String),
    Finish(bool),
}

impl Run {
    pub fn new(driving: bool) -> Self {
        Self {
            driving,
            ..Self::default()
        }
    }

    pub fn accept(&mut self, sequence: u64) {
        self.sequence = Some(sequence);
        self.inputs.retain(|_, (at, _)| *at == sequence);
        if !self.inputs.values().any(|(_, s)| *s == Input::Consumed) {
            self.turn = None;
        }
    }

    pub fn deleted(&mut self, id: &str, replacement: Option<&str>) {
        let Some((trigger, status)) = self.inputs.remove(id) else {
            return;
        };
        if let Some(next) = replacement {
            self.inputs
                .insert(next.to_owned(), (trigger, Input::Queued));
        } else if matches!(status, Input::StartingTurn | Input::InterruptedStart) {
            self.unconsumed_start = Some(trigger);
        }
    }

    pub fn awaiting_input(&self, through: u64) -> bool {
        !self.recovered
            && (self.sequence.is_some_and(|at| through < at)
                || self.inputs.values().any(|(_, status)| {
                    !matches!(
                        status,
                        Input::Consumed | Input::Interrupted | Input::InterruptedStart
                    )
                }))
    }

    pub fn unconsumed(&self) -> Vec<String> {
        self.inputs
            .iter()
            .filter(|(_, (_, status))| *status != Input::Consumed)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn restore_input(
        &mut self,
        old: &str,
        latest: String,
        read: TurnRead,
        current: Option<&str>,
    ) {
        if old != latest {
            self.deleted(old, Some(&latest));
        }
        if read.input_deleted || read.turn.as_ref().is_some_and(|turn| turn.ended) {
            self.inputs.remove(&latest);
        } else if let Some(turn) = read.turn
            && current == Some(turn.turn_id.as_str())
            && let Some((_, status)) = self.inputs.get_mut(&latest)
        {
            *status = Input::Consumed;
            self.turn = Some(turn.turn_id);
        }
    }

    pub fn cancel(
        &mut self,
        through: u64,
        turn: Option<&str>,
        scope: CancelScope,
    ) -> Option<Cancel> {
        let sequence = self.sequence?;
        if !self.driving {
            return Some(Cancel::Finish(false));
        }
        if let Some(target) = &self.stopped {
            return (turn.is_none() || turn != target.as_deref())
                .then_some(Cancel::Finish(!self.inputs.is_empty()));
        }
        if !self.recovered && through < self.paused.unwrap_or(sequence) {
            return None;
        }
        if scope != CancelScope::Branch
            && let Some(owned) = &self.turn
            && Some(owned.as_str()) == turn
        {
            self.stopped = Some(Some(owned.clone()));
            return Some(Cancel::StopTurn(owned.clone()));
        }
        let scoped = scope == CancelScope::Run;
        let starting = !self.recovered
            && self.paused.is_some()
            && self
                .inputs
                .values()
                .any(|(_, s)| matches!(s, Input::StartingTurn | Input::InterruptedStart));
        if !scoped && stops_turn(self.turn.as_deref(), turn, starting) {
            self.stopped = Some(turn.map(str::to_owned));
            return Some(Cancel::StopBranch);
        }
        if self.paused.is_none() {
            return Some(Cancel::Pause(scoped.then_some(sequence)));
        }
        for (id, (_, status)) in &mut self.inputs {
            if *status == Input::Queued {
                *status = Input::Withdrawing;
                return Some(Cancel::Withdraw(id.clone()));
            }
        }
        if scoped && self.unconsumed_start == Some(sequence) {
            return Some(Cancel::Finish(true));
        }
        (self.recovered
            || self.inputs.values().all(|(_, s)| {
                matches!(
                    s,
                    Input::AppliedDuringTurn
                        | Input::Interrupting
                        | Input::Interrupted
                        | Input::InterruptedStart
                )
            }))
        .then_some(Cancel::Finish(self.recovered || !self.inputs.is_empty()))
    }

    pub fn suggestion_turn(self) -> Option<String> {
        let (turn, trigger) = self.ended?;
        if let Some(observation) = self.observation
            && !matches!(observation.status, GoalRun::Stopped { turn_id: Some(id) } if id == turn)
        {
            return None;
        }
        (self.driving && self.sequence == Some(trigger)).then_some(turn)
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
                if let Some(run) =
                    run.filter(|r| !r.recovered && data.effective_mode() == InputMode::Queue)
                {
                    let continuation =
                        data.blocks.iter().any(|InputBlock::Raw { text, .. }| {
                            text.starts_with("<dim-goal kind=\"continuation\"")
                        });
                    if !continuation || run.trigger == 0 {
                        run.trigger = event.sequence;
                    }
                    if run.sequence.is_none_or(|at| at == run.trigger) {
                        run.inputs
                            .insert(event.id.clone(), (run.trigger, Input::Queued));
                    }
                }
            }
            (EventContent::InputApplied(data), Some(run)) => {
                if let Some((_, status)) = run.inputs.get_mut(&data.input_id) {
                    run.unconsumed_start = None;
                    *status = Input::applied(turn);
                }
                return;
            }
            (EventContent::InputConsumed(data), Some(run)) => {
                if let Some((_, status)) = run.inputs.get_mut(&data.input_id) {
                    run.unconsumed_start = None;
                    *status = Input::Consumed;
                    run.turn = turn.map(str::to_owned);
                }
                return;
            }
            (EventContent::StopInterrupt, Some(run)) => {
                for (_, status) in run.inputs.values_mut() {
                    *status = match (*status, turn) {
                        (Input::StartingTurn, None) => Input::InterruptedStart,
                        (Input::AppliedDuringTurn, None) => Input::Interrupted,
                        (Input::AppliedDuringTurn, Some(_)) => Input::Interrupting,
                        _ => continue,
                    };
                }
                return;
            }
            (EventContent::TurnEnd(data), Some(run)) => {
                run.ended = None;
                if let Some(turn) = run.turn.take().filter(|id| *id == data.turn_id)
                    && let Some((trigger, _)) =
                        run.inputs.values().find(|(_, s)| *s == Input::Consumed)
                {
                    run.ended = Some((turn, *trigger));
                }
                run.inputs.retain(|_, (trigger, status)| {
                    if *status == Input::StartingTurn {
                        run.unconsumed_start = Some(*trigger);
                    }
                    if *status == Input::Interrupting {
                        *status = Input::Interrupted;
                    }
                    *status != Input::Consumed
                });
            }
            (EventContent::InputDeleted(data), run) => {
                if let Some(run) = run {
                    run.deleted(&data.input_id, data.replaced_by.as_deref());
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
