use super::*;
use dim_agent_types::{ExtensionEvent, TimelinePosition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const KEY: &str = "goal/state";
const SCHEMA: &str = "goal-state/v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BusinessState {
    schema: String,
    pub(crate) operation: String,
    pub(crate) objective: Option<String>,
    pub(crate) state: text::State,
    pub(crate) judge: text::Judge,
    pub(crate) input_id: Option<String>,
}

impl BusinessState {
    pub(super) fn new(
        operation: &str,
        objective: Option<String>,
        state: text::State,
        judge: text::Judge,
        input_id: Option<String>,
    ) -> Self {
        Self {
            schema: SCHEMA.into(),
            operation: operation.into(),
            objective,
            state,
            judge,
            input_id,
        }
    }

    pub(crate) fn decode(data: Value) -> Result<Self, AgentError> {
        let value: Self = serde_json::from_value(data)
            .map_err(|error| AgentError::fault("Goal", error.to_string()))?;
        if value.schema != SCHEMA
            || !matches!(
                value.operation.as_str(),
                "set" | "edit" | "pause" | "resume" | "clear" | "completed" | "blocked"
            )
            || value.objective.as_ref().is_some_and(|objective| {
                objective.is_empty() || objective.chars().count() > crate::text::OBJECTIVE_MAX_CHARS
            })
            || value.input_id.as_ref().is_some_and(String::is_empty)
        {
            return Err(AgentError::fault("Goal", "invalid business state"));
        }
        Ok(value)
    }

    pub(super) fn draft(&self) -> Result<dim_agent_types::EventDraft, AgentError> {
        let data = serde_json::to_value(self)
            .map_err(|error| AgentError::fault("Goal", error.to_string()))?;
        Ok(EventKind::Extension(
            ExtensionEvent::new("goal", "state", data).expect("Goal business state key"),
        )
        .into())
    }

    pub(crate) fn trigger(&self) -> Option<&str> {
        self.input_id
            .as_deref()
            .filter(|_| matches!(self.operation.as_str(), "set" | "resume"))
    }

    fn ends_run(&self) -> bool {
        self.state != text::State::Active || self.trigger().is_some()
    }

    pub(crate) fn apply(&self, fold: &mut Fold) {
        fold.objective.clone_from(&self.objective);
        fold.state.clone_from(&self.state);
        fold.judge = self.judge;
        fold.local_blocks = 1;
        fold.live.state = self.objective.is_some();
    }
}

pub(crate) fn request(
    branch: &str,
    from: Option<u64>,
    through: u64,
    kinds: &[&str],
    fields: &[&str],
) -> TimelineQuery {
    TimelineQuery {
        scope: TimelineQueryScope::Branch,
        from: from.map(|sequence| TimelinePosition {
            branch_id: branch.into(),
            sequence,
        }),
        through: Some(through),
        include_publishing: false,
        query: QuerySpec {
            filter: Some(QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: kinds.iter().map(|kind| json!(kind)).collect(),
            }),
            select: QuerySelect::Fields {
                fields: fields.iter().map(|field| (*field).into()).collect(),
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: NonZeroU64::new(128).unwrap(),
            after: None,
        }),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "schema", deny_unknown_fields)]
pub(crate) enum RunRecord {
    #[serde(rename = "goal-run/v1")]
    Stopped {
        input_id: String,
        turn_id: Option<String>,
    },
}

struct ActiveRun {
    sequence: u64,
    input_id: String,
    turn_id: Option<String>,
    pending: Option<String>,
}

#[derive(Default)]
pub(super) struct Runs {
    open_turn: Option<String>,
    active: Option<ActiveRun>,
    last: Option<(u64, Option<String>)>,
    replacements: VecDeque<String>,
    batch_end: u64,
}

impl Runs {
    pub(super) fn cached(&self, sequence: u64) -> Option<GoalRun> {
        if self
            .active
            .as_ref()
            .is_some_and(|run| run.sequence == sequence)
        {
            return Some(GoalRun::Active);
        }
        let (at, turn_id) = self.last.as_ref()?;
        (*at == sequence).then(|| GoalRun::Stopped {
            turn_id: turn_id.clone(),
        })
    }

    pub(super) fn stop(&self, business: &BusinessState) -> Result<Option<EventDraft>, AgentError> {
        let Some(run) = self.active.as_ref().filter(|_| business.ends_run()) else {
            return Ok(None);
        };
        let data = serde_json::to_value(RunRecord::Stopped {
            input_id: run.input_id.clone(),
            turn_id: run.turn_id.clone(),
        })
        .map_err(|error| AgentError::fault("Goal", error.to_string()))?;
        Ok(Some(
            EventKind::Extension(ExtensionEvent::new("goal", "run", data).expect("Goal run key"))
                .into(),
        ))
    }

    pub(super) fn change(&mut self, sequence: u64, business: &BusinessState) {
        if business.ends_run()
            && let Some(run) = self.active.take()
        {
            self.last = Some((run.sequence, run.turn_id));
        }
        if let Some(input) = business.trigger() {
            self.active = Some(ActiveRun {
                sequence: sequence - 1,
                input_id: input.to_owned(),
                turn_id: None,
                pending: self.open_turn.as_ref().map(|_| input.to_owned()),
            });
        }
    }

    pub(super) fn observe(&mut self, event: &AgentEvent, batch_end: u64) {
        match &event.kind {
            EventKind::TurnStart(start) => self.open_turn = Some(start.turn_id.clone()),
            EventKind::TurnEnd(_) => self.open_turn = None,
            kind if fold::is_opening(kind) => *self = Self::default(),
            _ => {}
        }
        let Some(run) = &mut self.active else { return };
        match &event.kind {
            EventKind::TurnStart(_) => {
                run.turn_id.clone_from(&self.open_turn);
                run.pending = None;
            }
            EventKind::StopInterrupt(stop)
                if stop.scope == InterruptScope::Turn && self.open_turn.is_some() =>
            {
                run.turn_id.clone_from(&self.open_turn);
            }
            EventKind::InputConsumed(data) if run.pending.as_ref() == Some(&data.input_id) => {
                run.turn_id.clone_from(&self.open_turn);
                run.pending = None;
            }
            EventKind::InputMessage(_) if run.pending.is_some() && event.sequence < batch_end => {
                if self.batch_end != batch_end {
                    self.replacements.clear();
                    self.batch_end = batch_end;
                }
                self.replacements.push_back(event.id.clone());
            }
            EventKind::InputDeleted(data) if run.pending.is_some() => {
                let next = (event.sequence <= self.batch_end)
                    .then(|| self.replacements.pop_front())
                    .flatten();
                if run.pending.as_ref() == Some(&data.input_id) {
                    run.pending = next;
                }
            }
            _ => {}
        }
    }
}
