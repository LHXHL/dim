use crate::agents::portable::PromptRecoveryFold;
use dim_agent_runtime::{AgentError, Result};
use dim_agent_types::{
    AgentEvent, ContextCompactionResult, EventKind, ExtensionEvent, InputBlock, ROOT_BRANCH_ID,
    SessionForkedData, TurnEndData, TurnOutcome,
    portable::{ChainRemap, remap_chain_event_references},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const CUT_TURN_REASON: &str = "the fork cut off the turn";
const HOST_ADOPTED: &str = "host-config/adopted";

pub(crate) enum ForkPoint<'a> {
    Root(u64),
    Branch(&'a [(String, u64)], &'a ForkFacts),
}

#[derive(Clone, Default)]
pub(crate) struct ForkFacts {
    pub(crate) consumed_inputs: BTreeSet<String>,
    pub(crate) unfinished_execs: BTreeSet<String>,
    pub(crate) host_updates: BTreeMap<u64, AgentEvent>,
    pub(crate) missing_creation: Option<AgentEvent>,
}

pub(super) struct Segment {
    pub(super) branch: String,
    pub(super) through: u64,
}

pub(super) struct ChainEvent {
    pub(super) index: Option<usize>,
    pub(super) id: String,
    pub(super) sequence: u64,
    pub(super) create_at: u64,
    pub(super) tags: Option<Vec<String>>,
    pub(super) parent_call_id: Option<String>,
    pub(super) kind: EventKind,
}

pub(super) struct FlatEvent {
    pub(super) index: Option<usize>,
    pub(super) event: AgentEvent,
    pub(super) batch_end: u64,
    pub(super) rewritten: bool,
}

#[derive(Default)]
struct SegmentState {
    offset: u64,
    dropped: Vec<u64>,
    inserted: Vec<u64>,
}

struct BatchEvent {
    event: ChainEvent,
    rewritten: bool,
    drop: bool,
    undelivered: bool,
}

pub(super) struct Flattener {
    segments: Vec<Segment>,
    states: Vec<SegmentState>,
    index: usize,
    next: u64,
    ancestor: bool,
    root_through: u64,
    batch: Vec<BatchEvent>,
    batch_end: Option<u64>,
    open_turn: Option<String>,
    facts: ForkFacts,
    stripped_inputs: BTreeSet<String>,
    stripped_withdraws: BTreeSet<String>,
    stripped: BTreeMap<String, Option<String>>,
    pending: Vec<String>,
    dropped_indices: Vec<usize>,
    host_versions: BTreeMap<u64, u64>,
    prompt: PromptRecoveryFold,
}

impl Flattener {
    pub(super) fn new(segments: &[(String, u64)], facts: ForkFacts) -> Result<Flattener> {
        let Some((target, _)) = segments.last() else {
            return Err(AgentError::InvalidInput(
                "a branch fork needs at least one segment".into(),
            ));
        };
        if target == ROOT_BRANCH_ID && segments.len() == 1 {
            return Err(AgentError::InvalidInput(
                "a root fork does not need a chain".into(),
            ));
        }
        let states: Vec<SegmentState> = segments.iter().map(|_| SegmentState::default()).collect();
        Ok(Self {
            ancestor: segments.len() > 1,
            root_through: segments[0].1,
            segments: segments
                .iter()
                .map(|(branch, through)| Segment {
                    branch: branch.clone(),
                    through: *through,
                })
                .collect(),
            states,
            index: 0,
            next: 1,
            batch: vec![],
            batch_end: None,
            open_turn: None,
            facts,
            stripped_inputs: BTreeSet::new(),
            stripped_withdraws: BTreeSet::new(),
            stripped: BTreeMap::new(),
            pending: vec![],
            dropped_indices: vec![],
            host_versions: BTreeMap::new(),
            prompt: PromptRecoveryFold::default(),
        })
    }

    pub(super) fn push(
        &mut self,
        branch: &str,
        mut event: ChainEvent,
        batch_end: u64,
        out: &mut Vec<FlatEvent>,
    ) -> Result<()> {
        self.advance_to(branch, out)?;
        if self.batch_end.is_some_and(|end| end != batch_end) {
            self.flush(out)?;
        }
        self.rewrite_host_adoption(&mut event)?;
        let undelivered = match &event.kind {
            EventKind::PromptChanged(data) => {
                self.ancestor
                    && !data.inputs.is_empty()
                    && !data
                        .inputs
                        .iter()
                        .all(|input| self.facts.consumed_inputs.contains(input))
            }
            _ => false,
        };
        self.batch_end = Some(batch_end);
        let drop = self.strip(&event);
        let rewritten = matches!(
            &event.kind,
            EventKind::BranchStart(_)
                | EventKind::PromptChanged(_)
                | EventKind::ContextScope(_)
                | EventKind::ContextConfigured(_)
                | EventKind::ContextPrepare(_)
                | EventKind::ModelCall(_)
                | EventKind::ContextCompactionStart(_)
                | EventKind::ContextCompaction(_)
                | EventKind::InputMessage(_)
                | EventKind::InputWithdraw(_)
        );
        self.batch.push(BatchEvent {
            event,
            rewritten,
            drop,
            undelivered,
        });
        Ok(())
    }

    pub(super) fn finish(mut self, out: &mut Vec<FlatEvent>) -> Result<u64> {
        self.flush(out)?;
        self.close_segment(out);
        if self.next > 1 {
            self.emit(EventKind::SessionForked(SessionForkedData {}), out);
        }
        Ok(self.next - 1)
    }

    pub(super) fn take_dropped(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.dropped_indices)
    }

    fn advance_to(&mut self, branch: &str, out: &mut Vec<FlatEvent>) -> Result<()> {
        while self.segments[self.index].branch != branch {
            self.flush(out)?;
            self.close_segment(out);
            self.index += 1;
            if self.index == self.segments.len() {
                return Err(AgentError::Storage(format!(
                    "fork chain has no segment for branch {branch}"
                )));
            }
            self.states[self.index].offset = self.next - 1;
            self.ancestor = self.index + 1 < self.segments.len();
        }
        Ok(())
    }

    fn strip(&mut self, event: &ChainEvent) -> bool {
        match &event.kind {
            EventKind::BranchCreate(_)
            | EventKind::BranchCreateFailed(_)
            | EventKind::BranchEnd(_)
            | EventKind::BranchEnded(_)
            | EventKind::BranchDefault(_) => true,
            EventKind::Extension(extension) => match extension.key() {
                "attachments/referenced" => {
                    self.ancestor
                        && extension
                            .data()
                            .get("inputId")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !self.facts.consumed_inputs.contains(id))
                }
                "attachments/steer-candidate" => false,
                _ => matches!(extension.domain(), "context-usage" | "prompt-state"),
            },
            EventKind::ExecStarted(data) => {
                self.ancestor && self.facts.unfinished_execs.contains(&data.task_id)
            }
            EventKind::ExecEnded(data) => {
                self.ancestor && self.facts.unfinished_execs.contains(&data.task_id)
            }
            EventKind::InputMessage(_) => {
                self.ancestor && !self.facts.consumed_inputs.contains(&event.id) && {
                    self.stripped_inputs.insert(event.id.clone());
                    true
                }
            }
            EventKind::InputApplied(data) => self.stripped_inputs.contains(&data.input_id),
            EventKind::InputDeleted(data) => self.stripped_inputs.contains(&data.input_id),
            EventKind::InputWithdraw(data) => {
                let strip = self.stripped_inputs.contains(&data.input_id);
                if strip {
                    self.stripped_withdraws.insert(event.id.clone());
                }
                strip
            }
            _ => false,
        }
    }

    fn insert_before_batch(&mut self, event: AgentEvent, first: u64) -> u64 {
        let before = self
            .batch
            .iter()
            .filter(|item| item.event.index.is_none())
            .count();
        let sequence = self.next + before as u64;
        self.states[self.index].inserted.push(first);
        self.batch.insert(
            before,
            BatchEvent {
                event: chained(event),
                rewritten: false,
                drop: false,
                undelivered: false,
            },
        );
        sequence
    }

    fn rewrite_host_adoption(&mut self, event: &mut ChainEvent) -> Result<()> {
        let EventKind::Extension(extension) = &event.kind else {
            return Ok(());
        };
        if extension.key() != HOST_ADOPTED {
            return Ok(());
        }
        let Some(version) = extension.data().get("version").and_then(Value::as_u64) else {
            return Ok(());
        };
        if version == 0 {
            return Ok(());
        }
        let source = event.sequence;
        let first = self
            .batch
            .iter()
            .find(|item| item.event.index.is_some())
            .map_or(source, |item| item.event.sequence);
        let mapped = if version <= self.root_through {
            View {
                segments: &self.segments,
                states: &self.states,
                stripped: &self.stripped,
            }
            .sequence(ROOT_BRANCH_ID, version)
        } else if let Some(inserted) = self.host_versions.get(&version) {
            *inserted
        } else if let Some(update) = self.facts.host_updates.get(&version).cloned() {
            if let Some(creation) = self.facts.missing_creation.take() {
                self.insert_before_batch(creation, first);
            }
            let sequence = self.insert_before_batch(update, first);
            self.host_versions.insert(version, sequence);
            sequence
        } else {
            return Ok(());
        };
        let mut data = extension.data().clone();
        let Some(fields) = data.as_object_mut() else {
            return Ok(());
        };
        fields.insert("version".into(), mapped.into());
        let domain = extension.domain().to_owned();
        let name = extension.name().to_owned();
        event.kind = EventKind::Extension(
            ExtensionEvent::new(domain, name, data).map_err(AgentError::Storage)?,
        );
        Ok(())
    }

    fn flush(&mut self, out: &mut Vec<FlatEvent>) -> Result<()> {
        let Some(boundary) = self.batch_end.take() else {
            return Ok(());
        };
        let started = self.prompt.prompt_events;
        let mut kept: Vec<BatchEvent> = Vec::with_capacity(self.batch.len());
        for mut item in std::mem::take(&mut self.batch) {
            if let EventKind::Extension(extension) = &item.event.kind
                && extension.key() == "attachments/steer-candidate"
            {
                item.drop |= extension
                    .data()
                    .get("withdrawId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| self.stripped_withdraws.contains(id));
            }
            if item.drop {
                self.states[self.index].dropped.push(item.event.sequence);
                self.stripped.insert(item.event.id.clone(), None);
                self.pending.push(item.event.id);
                if let Some(index) = item.event.index {
                    self.dropped_indices.push(index);
                }
            } else {
                kept.push(item);
            }
        }
        if !kept.is_empty() {
            let first = kept
                .iter()
                .find(|item| item.event.index.is_some())
                .or_else(|| kept.first())
                .map(|item| item.event.id.clone());
            if let Some(first) = first {
                for id in std::mem::take(&mut self.pending) {
                    self.stripped.insert(id, Some(first.clone()));
                }
            }
            let last = self.next + kept.len() as u64 - 1;
            let branch = self.segments[self.index].branch.clone();
            for item in kept {
                let sequence = self.next;
                self.next += 1;
                let BatchEvent {
                    mut event,
                    rewritten,
                    drop: _,
                    undelivered,
                } = item;
                event.sequence = sequence;
                if rewritten {
                    let view = View {
                        segments: &self.segments,
                        states: &self.states,
                        stripped: &self.stripped,
                    };
                    remap_chain_event_references(&mut event.kind, &branch, &view);
                    if let EventKind::BranchStart(data) = &mut event.kind {
                        data.parent = None;
                        data.create_event = None;
                    }
                }
                normalize_event_keys(&mut event.kind, &self.segments[1..]);
                if undelivered && let EventKind::PromptChanged(data) = &mut event.kind {
                    self.prompt.retain_system(data);
                }
                match &event.kind {
                    EventKind::TurnStart(data) => self.open_turn = Some(data.turn_id.clone()),
                    EventKind::TurnEnd(_) => self.open_turn = None,
                    _ => {}
                }
                let index = event.index;
                let event = AgentEvent {
                    id: event.id,
                    sequence,
                    create_at: event.create_at,
                    tags: event.tags,
                    parent_call_id: event.parent_call_id,
                    kind: event.kind,
                };
                self.prompt.push(&event);
                out.push(FlatEvent {
                    index,
                    event,
                    batch_end: last,
                    rewritten,
                });
            }
        }
        if self.prompt.prompt_events > started {
            let kind = self.recovery_kind()?;
            self.states[self.index].inserted.push(boundary + 1);
            self.emit(kind, out);
        }
        Ok(())
    }

    fn recovery_kind(&self) -> Result<EventKind> {
        let recovered = self.prompt.snapshot();
        Ok(EventKind::Extension(
            ExtensionEvent::new("prompt-state", "recovered", recovered)
                .map_err(AgentError::Storage)?,
        ))
    }

    fn close_segment(&mut self, out: &mut Vec<FlatEvent>) {
        let Some(turn_id) = self.open_turn.take() else {
            return;
        };
        let kind = EventKind::TurnEnd(TurnEndData {
            turn_id,
            outcome: TurnOutcome::Cancelled {
                reason: CUT_TURN_REASON.into(),
            },
        });
        self.emit(kind, out);
    }

    fn emit(&mut self, kind: EventKind, out: &mut Vec<FlatEvent>) {
        let sequence = self.next;
        self.next += 1;
        out.push(FlatEvent {
            index: None,
            event: synthetic(kind, sequence),
            batch_end: sequence,
            rewritten: false,
        });
    }
}

fn chained(event: AgentEvent) -> ChainEvent {
    ChainEvent {
        index: None,
        id: event.id,
        sequence: event.sequence,
        create_at: event.create_at,
        tags: event.tags,
        parent_call_id: event.parent_call_id,
        kind: event.kind,
    }
}

fn synthetic(kind: EventKind, sequence: u64) -> AgentEvent {
    AgentEvent {
        id: uuid::Uuid::now_v7().to_string(),
        sequence,
        create_at: dim_agent_runtime::core::unix_millis(),
        tags: None,
        parent_call_id: None,
        kind,
    }
}

fn normalize_event_keys(kind: &mut EventKind, branches: &[Segment]) {
    let blocks = match kind {
        EventKind::InputMessage(data) => Some(&mut data.blocks[..]),
        EventKind::InputWithdraw(data) => data.steer.as_mut().map(|steer| &mut steer.blocks[..]),
        EventKind::ContextCompaction(data) => {
            if let ContextCompactionResult::Completed {
                context_baseline, ..
            } = &mut data.outcome
            {
                for entry in context_baseline {
                    normalize_key(&mut entry.key, branches);
                }
            }
            None
        }
        _ => None,
    };
    for block in blocks.into_iter().flatten() {
        if let InputBlock::Raw { key: Some(key), .. } = block {
            normalize_key(key, branches);
        }
    }
}

fn normalize_key(key: &mut String, branches: &[Segment]) {
    if let Some(start) = key.rfind(":{\"kind\":") {
        let mut scope = key[start + 1..].to_owned();
        for segment in branches {
            let old = format!("\"timeline\":\"{}\"", segment.branch);
            scope = scope.replace(&old, &format!("\"timeline\":\"{ROOT_BRANCH_ID}\""));
        }
        *key = format!("{}{scope}", &key[..=start]);
    }
    for segment in branches {
        if let Some(prefix) = key.strip_suffix(&format!(":branch:{}", segment.branch)) {
            *key = format!("{prefix}:branch:{ROOT_BRANCH_ID}");
        }
    }
}

struct View<'a> {
    segments: &'a [Segment],
    states: &'a [SegmentState],
    stripped: &'a BTreeMap<String, Option<String>>,
}

impl ChainRemap for View<'_> {
    fn sequence(&self, branch_id: &str, old: u64) -> u64 {
        if old == 0 {
            return 0;
        }
        let Some(position) = self.segments.iter().position(|s| s.branch == branch_id) else {
            return old;
        };
        let state = &self.states[position];
        let through = self.segments[position].through.min(old);
        let dropped = state.dropped.partition_point(|at| *at <= through) as u64;
        let inserted = state.inserted.iter().filter(|at| **at <= through).count() as u64;
        state.offset + through - dropped + inserted
    }

    fn retain_from(&self, stripped: &str) -> Option<String> {
        self.stripped.get(stripped).cloned().flatten()
    }
}
