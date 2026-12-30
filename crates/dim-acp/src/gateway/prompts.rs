mod activity;
mod receipts;
pub(super) mod subagents;
pub(super) mod tools;
use super::*;
pub(crate) use activity::Live;
pub(super) use activity::{ImageRead, InteractionChange};
use receipts::{Disposition, Receipt, lookup, stop_submission, submit};
use sha2::{Digest, Sha256};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;
use v2::ContentBlock as Block;

#[derive(Default)]
pub(super) struct State {
    pub(super) activity: activity::Activity,
    pub(super) live: activity::Live,
    pub(super) compaction_ended: HashSet<String>,
    pub(super) available_commands: Vec<v2::AvailableCommand>,
    pub(super) tools: tools::Tools,
    pub(super) subagents: subagents::Subagents,
    pub(super) switching: Option<resume::Switch>,
    pub(super) after_fork: std::collections::VecDeque<(UntypedMessage, Responder)>,
    pub(super) after_fork_configuring: bool,
    pub(super) delivery: resume::Delivery,
    pub(super) default_through: u64,
    pub(super) destination: Option<resume::Destination>,
    pub(super) submitted: HashSet<String>,
    pub(super) turn_inputs: Vec<String>,
    pub(super) turn_opening: bool,
    awaiting_receipt: HashMap<Uuid, Outstanding>,
    known_through: HashMap<String, Arc<AtomicU64>>,
    commands: std::collections::VecDeque<Local>,
    pending: Vec<Pending>,
    done: HashMap<v2::IdempotencyKey, String>,
    seen: HashMap<String, Notice>,
    submissions: Vec<Submission>,
    stops: Vec<Stop>,
    snapshot_releases: Vec<Release>,
    close_error: Option<Error>,
    pub(super) close_report: Option<CloseReport>,
}

#[derive(PartialEq)]
pub(super) enum CloseReport {
    Running,
    Idle,
    BackgroundChanged,
}

#[derive(PartialEq)]
enum StopTarget {
    Turn(String),
    Compaction {
        operation: Option<u64>,
        command: Option<Uuid>,
    },
}

#[derive(Clone)]
struct Release {
    branch: String,
    target: String,
    current: Option<String>,
    through: u64,
}

enum StopStage {
    Waiting {
        prompts: HashSet<Uuid>,
        releases: Vec<Release>,
    },
    Sent(Uuid),
}

struct Stop {
    branch: String,
    target: StopTarget,
    stage: StopStage,
}

impl Stop {
    fn awaiting_release(&self) -> bool {
        match &self.stage {
            StopStage::Waiting { releases, .. } => releases.iter().any(|r| r.current.is_some()),
            StopStage::Sent(_) => false,
        }
    }

    fn turn(&self) -> Option<(&str, &str)> {
        match &self.target {
            StopTarget::Turn(turn) => Some((&self.branch, turn)),
            _ => None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StopRequest<'a> {
    #[serde(flatten)]
    pub(super) target: Target<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) turn_id: Option<&'a str>,
}

pub(crate) enum LocalKind {
    Slash {
        name: String,
        words: String,
    },
    Goal {
        control: crate::lody::Action,
        branch: String,
    },
}

struct Local {
    token: Uuid,
    kind: LocalKind,
    compact: Option<ManualCompaction>,
    cancel: CancellationToken,
}

pub(crate) struct GoalOutcome {
    owner: u64,
    at: u64,
    read: Option<GoalRead>,
}

struct ManualCompaction {
    sent: Arc<OnceLock<bool>>,
    branch: String,
}

impl Local {
    fn cancel(&self) {
        if let Some(compact) = &self.compact
            && *compact.sent.get_or_init(|| false)
        {
            return;
        }
        self.cancel.cancel();
    }

    fn sent_compaction(&self, branch: &str) -> Option<Uuid> {
        let c = self.compact.as_ref()?;
        (c.branch == branch && c.sent.get() == Some(&true)).then_some(self.token)
    }
}

enum Notice {
    Released(u64),
    Deleted(Option<(String, u64)>),
}

#[derive(Clone)]
struct Outstanding {
    keyed: bool,
    input: Option<String>,
    submission: String,
    timed_out: bool,
}

impl Outstanding {
    fn private(token: Uuid) -> Self {
        Self {
            keyed: false,
            input: None,
            submission: token.to_string(),
            timed_out: true,
        }
    }
}

struct Pending {
    token: Uuid,
    key: Option<v2::IdempotencyKey>,
    attempt: u32,
    blocks: Vec<Block>,
    goal: Option<(crate::lody::Action, String)>,
    replies: Vec<Responder>,
    done: CancellationToken,
    stage: Stage,
    cancelled: bool,
    sent: bool,
    recheck: bool,
    redirected: bool,
    input: Option<Input>,
    withdraw_failed: Option<Error>,
}

#[derive(PartialEq)]
enum Origin {
    Inserted,
    Existing,
    Replacement,
}

struct Input {
    branch: String,
    id: String,
    origin: Origin,
    unchecked: bool,
}

#[derive(Clone)]
enum Phase {
    Unbound,
    Queued(String, u64),
    Released(String, u64),
    Consumed(u64),
    TurnEnded,
    Finished,
}

impl Phase {
    fn input(&self) -> Option<&str> {
        match self {
            Self::Queued(id, _) | Self::Released(id, _) => Some(id),
            _ => None,
        }
    }

    fn release(&mut self, id: &str, through: u64) {
        if matches!(self, Self::Unbound | Self::Queued(..)) {
            *self = Self::Released(id.to_owned(), through);
        }
    }
}

struct Submission {
    token: Uuid,
    sid: String,
    branch: String,
    phase: Phase,
    progress_through: u64,
    stop: SubmissionStop,
}
impl Submission {
    fn new(token: Uuid, sid: String, branch: String) -> Self {
        Self {
            token,
            sid,
            branch,
            phase: Phase::Unbound,
            progress_through: 0,
            stop: SubmissionStop::Idle,
        }
    }

    fn progress(&mut self, sequence: u64) {
        if sequence <= self.progress_through
            || matches!(
                self.phase,
                Phase::Consumed(_) | Phase::TurnEnded | Phase::Finished
            )
        {
            return;
        }
        self.progress_through = sequence;
        match &mut self.stop {
            SubmissionStop::Unconfirmed { .. } => self.stop = SubmissionStop::Wanted,
            SubmissionStop::InFlight { progress, .. } => *progress = true,
            _ => {}
        }
    }

    fn live(&self) -> bool {
        match self.phase {
            Phase::TurnEnded => false,
            Phase::Consumed(_) => !matches!(self.stop, SubmissionStop::Idle),
            Phase::Finished => matches!(self.stop, SubmissionStop::InFlight { .. }),
            _ => true,
        }
    }

    fn finish(&mut self) -> bool {
        self.phase = Phase::Finished;
        self.live()
    }
}
enum SubmissionStop {
    Idle,
    Wanted,
    InFlight { op: Operation, progress: bool },
    Unconfirmed { retry_on_close: bool },
}
impl SubmissionStop {
    fn blocking(&self) -> bool {
        matches!(
            self,
            Self::Wanted
                | Self::InFlight { .. }
                | Self::Unconfirmed {
                    retry_on_close: true
                }
        )
    }
}
struct Operation {
    id: Uuid,
    _cancel: tokio_util::sync::DropGuard,
}
enum Stage {
    Queued,
    Sending(Arc<OnceLock<bool>>, CancellationToken),
    Reading(Operation),
    Held,
    Retry(Uuid),
}

impl Pending {
    fn queued_on(&self, branch: &str) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.branch == branch)
    }
    fn holds(&self, id: &str) -> bool {
        self.input.as_ref().is_some_and(|input| input.id == id)
    }
    fn sid(&self, session: &str) -> String {
        self.key.as_ref().map_or_else(
            || self.token.to_string(),
            |key| submission(session, key, self.attempt),
        )
    }
    fn cancel(&mut self) {
        self.cancelled = true;
        self.withdraw_failed = None;
        self.abort_preparation();
    }
    fn abort_preparation(&self) {
        if let Stage::Sending(sent, abort) = &self.stage
            && sent.set(false).is_ok()
        {
            abort.cancel();
        }
    }
    fn written(&self) -> bool {
        self.sent || matches!(&self.stage, Stage::Sending(sent, _) if sent.get() == Some(&true))
    }
    fn operation(&self) -> Option<Uuid> {
        match &self.stage {
            Stage::Sending(..) => Some(self.token),
            Stage::Reading(op) => Some(op.id),
            _ => None,
        }
    }
}

pub(crate) enum Action {
    Cancel(Uuid),
    Command(
        Uuid,
        Result<Option<String>, Error>,
        Option<u64>,
        Option<GoalOutcome>,
    ),
    Stopped(Uuid, Result<(), Error>),
    Delivered(Uuid, Result<Delivery, Error>),
    Retry(Uuid),
}
pub(crate) enum Delivery {
    Found(Receipt),
    Submitted(Receipt),
    Rejected(Error),
    Refused(Error),
    Redirect(String),
    Command(LocalKind),
    Aborted,
    Missing,
    Removed(Option<u64>),
    FailedWithdrawal(Error, bool),
}

fn submission(id: &str, key: &v2::IdempotencyKey, n: u32) -> String {
    let hash = Sha256::new()
        .chain_update(b"dim-acp-v2-prompt\0")
        .chain_update((id.len() as u64).to_be_bytes())
        .chain_update(id)
        .chain_update(n.to_be_bytes())
        .chain_update(key.as_str())
        .finalize();
    uuid::Builder::from_custom_bytes(hash[..16].try_into().unwrap())
        .into_uuid()
        .to_string()
}

impl State {
    fn want_pending(&mut self, i: usize) {
        let p = &self.pending[i];
        if (p.written() || p.input.is_some())
            && let Some(r) = self.submissions.iter_mut().find(|r| r.token == p.token)
            && matches!(r.stop, SubmissionStop::Idle)
        {
            r.stop = SubmissionStop::Wanted;
        }
    }

    fn stopping(&self, token: Option<Uuid>) -> bool {
        self.submissions.iter().any(|r| match token {
            Some(token) => r.token == token && matches!(r.stop, SubmissionStop::InFlight { .. }),
            None => r.stop.blocking(),
        })
    }

    fn finish_submission(&mut self, token: Uuid) {
        self.submissions
            .retain_mut(|r| r.token != token || r.finish());
    }

    pub(super) fn recheck(&mut self) {
        for p in &mut self.pending {
            match p.stage {
                Stage::Held | Stage::Retry(_)
                    if self.submissions.iter().any(|r| {
                        r.token == p.token && matches!(r.stop, SubmissionStop::InFlight { .. })
                    }) =>
                {
                    p.recheck = true;
                }
                Stage::Held | Stage::Retry(_) => {
                    p.input.as_mut().unwrap().unchecked = true;
                    p.stage = Stage::Held;
                }
                Stage::Sending(..) | Stage::Reading(_) => p.recheck = true,
                Stage::Queued => {}
            }
        }
    }

    pub(super) fn discard_compaction_stop(
        &mut self,
        branch: &str,
        expired: impl Fn(Option<u64>) -> bool,
    ) {
        self.stops.retain(|stop| {
            stop.branch != branch
                || matches!(stop.stage, StopStage::Sent(_))
                || match stop.target {
                    StopTarget::Turn(_) => true,
                    StopTarget::Compaction { operation, .. } => !expired(operation),
                }
        });
    }

    fn releases(&mut self) -> impl Iterator<Item = &mut Release> {
        self.stops
            .iter_mut()
            .flat_map(|s| match &mut s.stage {
                StopStage::Waiting { releases, .. } => releases.as_mut_slice(),
                StopStage::Sent(_) => &mut [],
            })
            .chain(&mut self.snapshot_releases)
    }

    fn wait_for_release(&mut self, receipt: &Receipt, local: bool, received: u64, i: usize) {
        if self.seen.contains_key(receipt.input()) {
            return;
        }
        for stop in &mut self.stops {
            if stop.branch == receipt.branch_id
                && let StopTarget::Compaction { operation, .. } = stop.target
                && (local || receipt.event.sequence > operation.unwrap_or(received))
                && let StopStage::Waiting { releases, .. } = &mut stop.stage
            {
                let current = self.pending[i]
                    .input
                    .as_ref()
                    .map_or(&receipt.event.id, |input| &input.id);
                releases.push(Release {
                    branch: receipt.branch_id.clone(),
                    target: receipt.input().to_owned(),
                    current: Some(current.clone()),
                    through: receipt.event.sequence,
                });
            }
        }
    }

    fn observe_through(&mut self, branch: String, through: u64) {
        let known = self.known_through.entry(branch).or_default();
        known.fetch_max(through, Ordering::Relaxed);
    }

    pub(super) fn replay_events(
        &self,
        branch: &str,
        events: Vec<Value>,
    ) -> Result<Vec<Event>, Error> {
        let events = events
            .into_iter()
            .map(decode_native)
            .collect::<Result<Vec<Event>, _>>()?;
        if events
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
        {
            return Err(Error::internal_error());
        }
        if let Some(known) = self.known_through.get(branch)
            && let Some(event) = events.iter().rev().find(|event| {
                matches!(
                    event.content,
                    EventContent::TurnStart(_)
                        | EventContent::Compaction(_)
                        | EventContent::CompactionSummary(_)
                )
            })
        {
            known.fetch_max(event.sequence, Ordering::Relaxed);
        }
        Ok(events)
    }

    fn command_cancelled(&self, local: &Local, closing: bool) -> bool {
        closing
            || local.cancel.is_cancelled()
            || self.stops.iter().any(|stop| {
                matches!(
                    stop.target,
                    StopTarget::Compaction { command: Some(id), .. } if id == local.token
                )
            })
    }

    fn compact_reply(&mut self, token: Uuid, through: Option<u64>) {
        self.stops.retain(|stop| {
            let StopTarget::Compaction { operation, command } = stop.target else {
                return true;
            };
            command != Some(token)
                || matches!(stop.stage, StopStage::Sent(_))
                || through.is_some_and(|end| operation.is_some_and(|id| id > end))
        });
    }

    fn next_stop<'a>(
        &'a mut self,
        session_id: &'a str,
        projection: &Projection,
        received: u64,
    ) -> Option<(Uuid, StopRequest<'a>)> {
        let switching = self.switching.is_some() || self.destination.is_some();
        let manual = self.activity.manual().or(self.activity.pending_manual);
        let cmd = self
            .commands
            .front()
            .and_then(|local| local.sent_compaction(&projection.branch));
        let mut stopping_command = false;
        self.stops.retain(|stop| {
            let StopTarget::Compaction { operation, command } = stop.target else {
                return true;
            };
            let local = cmd.is_some() && cmd == command;
            if matches!(stop.stage, StopStage::Sent(_)) {
                stopping_command |= local;
                return true;
            }
            if stop.branch != projection.branch || !switching && projection.turn.is_some() {
                return false;
            }
            operation.map_or(local, |id| Some(id) == manual)
        });
        let defer_compaction = switching
            || stopping_command
            || manual.is_none()
            || self
                .known_through
                .get(&projection.branch)
                .is_some_and(|end| end.load(Ordering::Relaxed) > received);
        let stop = self.stops.iter_mut().find(|stop| match &stop.stage {
            StopStage::Sent(_) => false,
            _ if defer_compaction && matches!(stop.target, StopTarget::Compaction { .. }) => false,
            StopStage::Waiting { .. }
                if matches!(stop.target, StopTarget::Compaction { .. })
                    && self
                        .submissions
                        .iter()
                        .any(|r| r.branch == stop.branch && r.stop.blocking()) =>
            {
                false
            }
            StopStage::Waiting { prompts, .. } => {
                !stop.awaiting_release()
                    && !self.pending.iter().any(|p| {
                        prompts.contains(&p.token)
                            && p.withdraw_failed.is_none()
                            && p.queued_on(&stop.branch)
                    })
            }
        })?;
        let token = Uuid::new_v4();
        stop.stage = StopStage::Sent(token);
        let turn_id = match &mut stop.target {
            StopTarget::Turn(id) => Some(id.as_str()),
            StopTarget::Compaction { operation, command } => {
                *operation = manual;
                if let Some(local) = self.commands.front()
                    && *command == Some(local.token)
                {
                    local.cancel.cancel();
                }
                None
            }
        };
        Some((
            token,
            StopRequest {
                target: Target {
                    session_id,
                    branch_id: &stop.branch,
                },
                turn_id,
            },
        ))
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn reset_turn(&mut self) {
        self.turn_inputs.clear();
        self.turn_opening = false;
    }

    fn lost(&mut self) {
        self.switching = None;
        self.live.clear();
        self.after_fork_configuring = false;
        self.reset_turn();
        self.awaiting_receipt
            .retain(|_, receipt| !receipt.keyed && receipt.input.is_none());
        for local in self.commands.drain(..) {
            local.cancel();
        }
        self.close_error = None;
        self.seen.clear();
        self.submissions.retain_mut(|r| match r.stop {
            _ if matches!(r.phase, Phase::Finished) => false,
            SubmissionStop::InFlight { .. } | SubmissionStop::Unconfirmed { .. } => {
                r.stop = SubmissionStop::Wanted;
                true
            }
            _ => true,
        });
        self.stops.retain(|stop| {
            matches!(stop.stage, StopStage::Waiting { .. })
                && !matches!(
                    stop.target,
                    StopTarget::Compaction {
                        operation: None,
                        ..
                    }
                )
        });
        for p in &mut self.pending {
            if let Stage::Sending(sent, abort) = &p.stage {
                p.sent |= *sent.get_or_init(|| false);
                abort.cancel();
                if p.sent && p.key.is_none() {
                    self.awaiting_receipt
                        .insert(p.token, Outstanding::private(p.token));
                }
            }
            p.recheck = false;
            p.stage = if let Some(input) = &mut p.input {
                p.withdraw_failed = None;
                input.unchecked = true;
                if p.cancelled && p.sent && matches!(p.stage, Stage::Reading(_)) {
                    Stage::Queued
                } else {
                    Stage::Held
                }
            } else {
                Stage::Queued
            };
        }
    }
    fn observe(&mut self, i: usize, mut notice: Notice) -> Result<(), Error> {
        loop {
            let token = self.pending[i].token;
            let stopping = self.stopping(Some(token));
            let p = &mut self.pending[i];
            let input = p.input.as_mut().unwrap();
            match notice {
                Notice::Released(through) => {
                    let id = input.id.clone();
                    if let Some(r) = self.submissions.iter_mut().find(|r| r.token == token) {
                        r.phase.release(&id, through);
                    }
                    return self.finish(i, Ok(id));
                }
                Notice::Deleted(Some((next, at))) => {
                    if let Some(r) = self.submissions.iter_mut().find(|r| r.token == token)
                        && matches!(r.phase, Phase::Queued(_, last) if last < at)
                    {
                        r.phase = Phase::Queued(next.clone(), at);
                    }
                    input.id = next;
                    input.origin = Origin::Replacement;
                    p.withdraw_failed = None;
                    p.stage = Stage::Held;
                    let Some(early) = self.seen.remove(&input.id) else {
                        return Ok(());
                    };
                    notice = early;
                }
                Notice::Deleted(None) if input.unchecked || input.origin != Origin::Inserted => {
                    input.unchecked = true;
                    if stopping || matches!(p.stage, Stage::Reading(_)) {
                        self.seen.insert(input.id.clone(), notice);
                    } else {
                        p.stage = Stage::Held;
                    }
                    return Ok(());
                }
                Notice::Deleted(None) => return self.finish(i, Err(Error::request_cancelled())),
            }
        }
    }

    pub(super) fn for_snapshot(&mut self, replay: Option<&str>) -> Self {
        let mut state = Self::default();
        if let Some(branch) = replay {
            let known = self.known_through.entry(branch.into()).or_default();
            state.known_through.insert(branch.into(), known.clone());
        }
        state.snapshot_releases.extend(
            self.releases()
                .filter(|r| r.current.is_some())
                .map(|r| r.clone()),
        );
        state
            .submissions
            .extend(self.submissions.iter().map(|r| Submission {
                token: r.token,
                sid: r.sid.clone(),
                branch: r.branch.clone(),
                phase: r.phase.clone(),
                progress_through: r.progress_through,
                stop: SubmissionStop::Idle,
            }));
        state
            .submitted
            .extend(self.submissions.iter().filter_map(|r| {
                let id = r.phase.input()?;
                self.submitted.get(id).cloned()
            }));
        state.awaiting_receipt.extend(
            self.awaiting_receipt
                .iter()
                .filter(|(_, r)| !r.keyed && r.input.is_none())
                .map(|(op, r)| (*op, r.clone())),
        );
        for p in &self.pending {
            if p.key.is_none() && p.written() && p.input.is_none() {
                state
                    .awaiting_receipt
                    .insert(p.token, Outstanding::private(p.token));
            }
        }
        state
    }

    fn stop_progress(&mut self, branch: &str, sequence: u64, deleted: Option<&str>) {
        for r in &mut self.submissions {
            if r.branch == branch && (deleted.is_none() || r.phase.input() != deleted) {
                r.progress(sequence);
            }
        }
    }

    pub(super) fn retire_consumed(&mut self, branch: &str, through: u64) {
        for r in &mut self.submissions {
            if r.branch == branch && matches!(r.phase, Phase::Consumed(at) if at <= through) {
                r.phase = Phase::TurnEnded;
            }
        }
    }

    pub(super) fn snapshot_pending(&mut self, branch: &str, through: u64, ids: &HashSet<&str>) {
        for r in &mut self.submissions {
            if r.branch == branch
                && let Phase::Released(id, at) = &r.phase
                && *at <= through
                && !ids.contains(id.as_str())
            {
                r.finish();
            }
        }
    }

    pub(super) fn end_branch(&mut self, branch: &str) {
        for r in &mut self.submissions {
            if r.branch == branch && !matches!(r.phase, Phase::TurnEnded) {
                r.finish();
            }
        }
    }

    pub(super) fn reconcile(&mut self, snapshot: &Self) {
        for release in self.releases() {
            if let Some(seen) = snapshot.snapshot_releases.iter().find(|r| {
                r.branch == release.branch
                    && r.target == release.target
                    && r.through > release.through
            }) {
                release.clone_from(seen);
            }
        }
        let rows: HashMap<_, _> = snapshot
            .submissions
            .iter()
            .map(|s| ((s.token, &s.sid), s))
            .collect();
        self.submissions.retain_mut(|r| {
            let Some(seen) = rows.get(&(r.token, &r.sid)) else {
                return true;
            };
            if matches!(r.phase, Phase::Unbound) && !matches!(seen.phase, Phase::Unbound) {
                r.branch.clone_from(&seen.branch);
            }
            if r.branch != seen.branch {
                return true;
            }
            match (&r.phase, &seen.phase) {
                (_, Phase::TurnEnded) => return false,
                (Phase::Finished, _) | (_, Phase::Unbound) => {}
                (Phase::Queued(_, last), Phase::Queued(_, at)) if last < at => {
                    r.phase.clone_from(&seen.phase);
                }
                (_, Phase::Finished | Phase::Consumed(_))
                | (Phase::Unbound, _)
                | (Phase::Queued(..), Phase::Released(..)) => {
                    r.phase.clone_from(&seen.phase);
                }
                _ => {}
            }
            r.progress(seen.progress_through);
            r.live()
        });
    }

    fn replace_input(&mut self, previous: &str, next: &str) {
        if self.submitted.remove(previous) {
            self.submitted.insert(next.to_owned());
        }
        for receipt in self.awaiting_receipt.values_mut() {
            if receipt.input.as_deref() == Some(previous) {
                receipt.input = Some(next.to_owned());
            }
        }
    }

    pub(super) fn observe_submission(&mut self, branch: &str, event: &Event) {
        if matches!(event.content, EventContent::TurnEnd(_)) {
            self.retire_consumed(branch, event.sequence);
        }
        if let EventContent::InputDeleted(d) = &event.content {
            if let Some(next) = &d.replaced_by {
                self.replace_input(&d.input_id, next);
                for r in &mut self.submissions {
                    if r.branch == branch
                        && let Phase::Queued(id, _) = &r.phase
                        && *id == d.input_id
                    {
                        r.phase = Phase::Queued(next.clone(), event.sequence);
                    }
                }
                let mut edited = None;
                for release in self.releases() {
                    if release.branch == branch && release.current.as_ref() == Some(&d.input_id) {
                        release.current = Some(next.clone());
                        release.through = event.sequence;
                        edited = Some(release.target.clone());
                    }
                }
                self.stop_progress(
                    branch,
                    event.sequence,
                    Some(edited.as_ref().unwrap_or(next)),
                );
            } else {
                self.stop_progress(branch, event.sequence, Some(&d.input_id));
                self.submitted.remove(&d.input_id);
                for r in &mut self.submissions {
                    if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                        r.finish();
                    }
                }
            }
        }
        if let EventContent::InputApplied(d) = &event.content {
            for release in self.releases() {
                if release.branch == branch && release.target == d.input_id {
                    release.current = None;
                    release.through = event.sequence;
                }
            }
            for r in &mut self.submissions {
                if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                    r.phase.release(&d.input_id, event.sequence);
                }
            }
        }
        if let EventContent::InputConsumed(d) = &event.content {
            for r in &mut self.submissions {
                if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                    r.phase = Phase::Consumed(event.sequence);
                }
            }
        }
        if let EventContent::Input(d) = &event.content
            && let Some(sid) = &d.submission_id
        {
            for r in &mut self.submissions {
                if r.sid == *sid && matches!(r.phase, Phase::Unbound) {
                    r.branch = branch.to_owned();
                    r.phase = Phase::Queued(event.id.clone(), event.sequence);
                }
            }
            for receipt in self
                .awaiting_receipt
                .values_mut()
                .filter(|r| r.submission == *sid && r.input.is_none())
            {
                receipt.input = Some(event.id.clone());
                if !receipt.keyed {
                    self.submitted.insert(event.id.clone());
                }
            }
        }
    }

    pub(super) fn event(&mut self, notice: &EventNotice) -> Result<(), Error> {
        if let EventContent::Input(d) = &notice.event.content
            && let Some(sid) = &d.submission_id
            && let Some(i) = self.pending.iter().position(|p| {
                matches!(&p.stage, Stage::Sending(sent, _) if sent.get() == Some(&true))
                    && p.sid(&notice.session_id) == *sid
            })
        {
            let p = &mut self.pending[i];
            p.sent = true;
            self.awaiting_receipt.insert(
                p.token,
                Outstanding {
                    keyed: p.key.is_some(),
                    input: None,
                    submission: sid.clone(),
                    timed_out: false,
                },
            );
            self.bind(
                i,
                notice.branch_id.clone(),
                notice.event.id.clone(),
                Origin::Inserted,
            )?;
        }
        self.observe_submission(&notice.branch_id, &notice.event);
        if matches!(
            notice.event.content,
            EventContent::InputDeleted(_)
                | EventContent::InputConsumed(_)
                | EventContent::TurnEnd(_)
        ) {
            self.submissions.retain(Submission::live);
        }
        if self.pending.is_empty() {
            return Ok(());
        }
        let (id, notice) = match &notice.event.content {
            EventContent::InputApplied(d) => (&d.input_id, Notice::Released(notice.event.sequence)),
            EventContent::InputDeleted(d) => (
                &d.input_id,
                Notice::Deleted(
                    d.replaced_by
                        .clone()
                        .map(|next| (next, notice.event.sequence)),
                ),
            ),
            _ => return Ok(()),
        };
        if let Some(i) = self.pending.iter().position(|p| p.holds(id)) {
            self.observe(i, notice)
        } else {
            self.seen.entry(id.clone()).or_insert(notice);
            Ok(())
        }
    }
    fn bind(&mut self, i: usize, branch: String, id: String, origin: Origin) -> Result<(), Error> {
        let token = self.pending[i].token;
        if let Some(r) = self.submissions.iter_mut().find(|r| r.token == token)
            && matches!(r.phase, Phase::Unbound | Phase::Queued(..))
        {
            r.branch.clone_from(&branch);
            if r.phase.input() != Some(&id) {
                r.phase = Phase::Queued(id.clone(), 0);
            }
            if self.pending[i].input.is_none()
                && matches!(r.stop, SubmissionStop::Unconfirmed { .. })
            {
                r.stop = SubmissionStop::Wanted;
            }
        }
        let p = &mut self.pending[i];
        if !p.holds(&id) {
            p.withdraw_failed = None;
        }
        let early = self.seen.remove(&id);
        p.input = Some(Input {
            branch,
            id,
            origin,
            unchecked: std::mem::take(&mut p.recheck),
        });
        p.stage = Stage::Held;
        if let Some(notice) = early {
            self.observe(i, notice)?;
        }
        Ok(())
    }
    fn finish(&mut self, i: usize, result: Result<String, Error>) -> Result<(), Error> {
        self.settle(i, result, false)
    }
    fn settle(&mut self, i: usize, res: Result<String, Error>, unknown: bool) -> Result<(), Error> {
        let p = self.pending.remove(i);
        if res.is_err() {
            if unknown {
                self.submissions.retain(|r| {
                    r.token != p.token
                        || r.stop.blocking()
                        || matches!(r.phase, Phase::Released(..) | Phase::Consumed(_))
                });
            } else {
                self.finish_submission(p.token);
            }
        }
        p.done.cancel();
        if self.pending.is_empty() {
            self.seen.clear();
        }
        if let (Ok(mid), Some(key)) = (&res, p.key) {
            self.done.insert(key, mid.clone());
        }
        for reply in p.replies {
            reply.respond_with_result(res.clone().map(v2::PromptResponse::new))?;
        }
        Ok(())
    }
    pub(super) fn fail_after_fork(&mut self, error: Error) -> Result<(), Error> {
        while let Some((_, reply)) = self.after_fork.pop_front() {
            let err = if reply.cancellation().is_cancelled() {
                Error::request_cancelled()
            } else {
                error.clone()
            };
            reply.respond_with_error(err)?;
        }
        Ok(())
    }

    pub(super) fn abandon(&mut self, post_fork_error: Error) -> Result<(), Error> {
        self.after_fork_configuring = false;
        self.submissions.clear();
        self.fail_after_fork(post_fork_error)?;
        for local in self.commands.drain(..) {
            local.cancel();
        }
        while let Some(p) = self.pending.first() {
            p.abort_preparation();
            let error = if !p.written() && p.input.is_none() && p.key.is_none() && p.cancelled {
                Error::request_cancelled()
            } else {
                rpc::unavailable()
            };
            self.finish(0, Err(error))?;
        }
        Ok(())
    }
    pub(super) fn close_timeout(&mut self, id: &str) -> Result<(), Error> {
        for r in &mut self.submissions {
            if self.awaiting_receipt.contains_key(&r.token)
                && matches!(r.stop, SubmissionStop::Idle)
            {
                r.stop = SubmissionStop::Wanted;
            }
        }
        for receipt in self.awaiting_receipt.values_mut() {
            receipt.timed_out = true;
        }
        for i in (0..self.pending.len()).rev() {
            let p = &self.pending[i];
            if p.operation().is_some() || self.awaiting_receipt.contains_key(&p.token) {
                if matches!(p.stage, Stage::Sending(..)) && p.written() {
                    self.awaiting_receipt.insert(
                        p.token,
                        Outstanding {
                            keyed: p.key.is_some(),
                            input: None,
                            submission: p.sid(id),
                            timed_out: true,
                        },
                    );
                }
                let error = submission_unknown(id, &p.sid(id));
                self.want_pending(i);
                self.settle(i, Err(error), true)?;
            }
        }
        Ok(())
    }
    pub(super) fn close(&mut self, projection: &Projection) {
        self.close_error = None;
        self.cancel_pending();
        for i in 0..self.pending.len() {
            if self.pending[i].input.is_some() {
                self.want_pending(i);
            }
        }
        for r in &mut self.submissions {
            if let SubmissionStop::Unconfirmed { retry_on_close } = &mut r.stop
                && !matches!(r.phase, Phase::Consumed(_))
            {
                *retry_on_close = true;
            }
        }
        self.stop_owned(projection, None);
    }

    fn stop_owned(&mut self, projection: &Projection, token: Option<Uuid>) {
        if projection.turn.is_some() || self.activity.manual().is_none() {
            return;
        }
        for r in &mut self.submissions {
            if token.is_none_or(|id| id == r.token)
                && r.branch == projection.branch
                && let Phase::Released(mid, _) = &r.phase
                && self.submitted.contains(mid)
                && matches!(r.stop, SubmissionStop::Idle)
            {
                r.stop = SubmissionStop::Wanted;
            }
        }
    }
    fn cancel_pending(&mut self) {
        for p in &mut self.pending {
            p.cancel();
        }
        for local in &self.commands {
            local.cancel();
        }
    }
}

impl Session {
    pub(super) fn stopping_turns(&self) -> impl Iterator<Item = (&str, &str)> {
        self.v2.stops.iter().filter_map(Stop::turn)
    }

    fn active_turn(&self) -> Option<(&str, &str)> {
        if let Some(next) = &self.v2.destination {
            return Some((next.branch.as_deref()?, next.turn.as_deref()?));
        }
        Some((&self.projection.branch, self.projection.turn.as_deref()?))
    }

    pub(super) fn cancelling_turn(&self) -> Option<(&str, &str)> {
        let active = self.active_turn()?;
        self.stopping_turns().find(|target| *target == active)
    }

    pub(super) fn cancel_v2(&mut self) {
        let v = &mut self.v2;
        let branch = &self.projection.branch;
        v.cancel_pending();
        for i in 0..v.pending.len() {
            v.want_pending(i);
        }
        let (branch, target) = if let Some(next) = &v.destination {
            let (Some(branch), Some(turn)) = (&next.branch, &next.turn) else {
                return;
            };
            (branch, StopTarget::Turn(turn.clone()))
        } else if v
            .switching
            .as_ref()
            .is_some_and(|switch| !switch.reconnecting())
        {
            return;
        } else if let Some(turn) = &self.projection.turn {
            (branch, StopTarget::Turn(turn.clone()))
        } else {
            for r in &mut v.submissions {
                if matches!(r.phase, Phase::Released(..))
                    && r.branch == *branch
                    && matches!(r.stop, SubmissionStop::Idle)
                {
                    r.stop = SubmissionStop::Wanted;
                }
            }
            let running = v.activity.manual();
            let command = v
                .commands
                .front()
                .and_then(|local| local.sent_compaction(branch));
            if command.is_none() && running.is_none() {
                return;
            }
            (
                branch,
                StopTarget::Compaction {
                    operation: running.or(v.activity.pending_manual),
                    command,
                },
            )
        };
        let prompts = v
            .pending
            .iter()
            .filter(|p| p.queued_on(branch))
            .map(|p| p.token)
            .collect();
        let waiting = StopStage::Waiting {
            prompts,
            releases: Vec::new(),
        };
        for stop in v.stops.iter_mut().filter(|s| s.branch == *branch) {
            use StopTarget::Compaction;
            if matches!(stop.stage, StopStage::Waiting { .. })
                && (stop.target == target
                    || matches!(
                        (&stop.target, &target),
                        (Compaction { .. }, Compaction { .. })
                    ))
            {
                stop.target = target;
                stop.stage = waiting;
                return;
            }
            match (&stop.target, &target) {
                (
                    Compaction { operation, command },
                    Compaction {
                        operation: selected,
                        command: local,
                    },
                ) => {
                    if selected.is_some() && operation == selected
                        || selected.is_none() && command == local
                    {
                        return;
                    }
                }
                (a, b) if a == b => return,
                _ => {}
            }
        }
        v.stops.push(Stop {
            branch: branch.clone(),
            target,
            stage: waiting,
        });
    }

    pub(super) fn closed_v2(&mut self, id: &str) -> Result<Vec<v2::SessionUpdate>, Error> {
        let mut updates = self.v2.tools.calls(true);
        let background = self.v2.tools.release();
        let announced = !background.is_empty();
        updates.extend(background);
        updates.extend(self.v2.tools.finish_foreground(
            None,
            v2::ToolCallStatus::Cancelled,
            self.turn_ids,
        ));
        let report = self.v2.close_report.take();
        let running = report
            .as_ref()
            .map_or_else(|| self.active_v2(), |last| *last == CloseReport::Running);
        updates.extend(self.cancel_active_compactions("Cancelled: session closed"));
        self.v2.abandon(v2::Error::session_not_found(id).into())?;
        self.projection.turn = None;
        self.v2.activity.pending_manual = None;
        updates.extend(if running {
            self.snapshot(Some(v2::StopReason::Cancelled))
        } else if announced || report == Some(CloseReport::BackgroundChanged) {
            self.snapshot(None)
        } else {
            None
        });
        Ok(updates)
    }

    pub(super) fn reopen_v2(&mut self) -> Option<v2::SessionUpdate> {
        self.v2.close_report = None;
        self.snapshot(None)
    }

    pub(super) fn disconnected_v2(&mut self, closing: bool) -> Option<v2::SessionUpdate> {
        let command = self
            .v2
            .commands
            .front()
            .map(|local| self.v2.command_cancelled(local, closing));
        std::mem::take(&mut self.images.connection).cancel();
        self.v2.lost();
        let reason = if command? {
            v2::StopReason::Cancelled
        } else {
            activity::failure("App Server disconnected", false)
        };
        self.settle_v2(reason)
    }
}

impl Gateway {
    pub(super) fn prompt_v2(
        &mut self,
        r: v2::PromptRequest,
        reply: Responder,
    ) -> Result<(), Error> {
        let goal = match crate::lody::goal_control_v2(
            r.meta.as_ref(),
            self.declarations.goal,
            self.rpc.supports("session.goal"),
        ) {
            Ok(goal) => goal,
            Err(error) => return reply.respond_with_error(error),
        };
        let id = r.session_id.to_string();
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return reply.respond_with_error(self.missing(id));
        };
        if s.removal.is_some() {
            return reply.respond_with_error(self.missing(id));
        }
        if let Some(control) = &goal {
            if !s.config.methods.contains(control.action.method())
                || !s.config.methods.contains("session.goal.get")
            {
                return reply.respond_with_error(crate::lody::unsupported("goalControl"));
            }
        } else if r.prompt.is_empty() {
            return reply.respond_with_error(Error::invalid_params());
        }
        let key = r.idempotency_key;
        if let Some(mid) = key.as_ref().and_then(|key| s.v2.done.get(key)) {
            return reply.respond(v2::PromptResponse::new(mid.clone()));
        }
        if let Some(turn) = s.suggestion.clear() {
            self.outbox.suggestion(&self.cx, &id, &turn, None)?;
        }
        let cancel = reply.cancellation();
        let previous =
            s.v2.pending
                .iter()
                .rposition(|p| key.is_some() && p.key == key);
        if let Some(i) = previous {
            let p = &mut s.v2.pending[i];
            let cancelled =
                !p.cancelled && p.replies.iter().any(|r| r.cancellation().is_cancelled());
            if cancelled {
                p.cancel();
            }
            if matches!(p.stage, Stage::Retry(_)) {
                p.stage = Stage::Held;
            }
            if cancelled {
                s.v2.want_pending(i);
            }
        }
        let (token, done) = if let Some(i) = previous.filter(|&i| !s.v2.pending[i].cancelled) {
            let p = &mut s.v2.pending[i];
            p.replies.push(reply);
            (p.token, p.done.clone())
        } else {
            let token = Uuid::new_v4();
            let done = CancellationToken::new();
            let blocks = if goal.is_some() { Vec::new() } else { r.prompt };
            let goal = goal.map(|action| (action, s.projection.branch.clone()));
            s.v2.pending.push(Pending {
                token,
                key,
                attempt: 0,
                blocks,
                goal,
                replies: vec![reply],
                done: done.clone(),
                cancelled: false,
                sent: false,
                recheck: false,
                redirected: false,
                input: None,
                withdraw_failed: None,
                stage: Stage::Queued,
            });
            (token, done)
        };
        let incoming = self.incoming.clone();
        let rpc = self.rpc.clone();
        let session = id.clone();
        let stop = self.work_stop.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                _=stop.cancelled()=>{},
                _=done.cancelled()=>{},
                _=cancel.cancelled()=>{
                    let work = Work::PromptV2(session, Action::Cancel(token));
                    let item = Incoming::Work(rpc.generation(), Box::new(work));
                    let _ = incoming.send(item).await;
                }
            }
        });
        self.drive_v2(id)
    }
    fn start_command(&mut self, id: String) {
        let managed = self.managed();
        let mcp = self.mcp.clone();
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return;
        };
        if s.removal == Some(Removal::Closed) {
            return;
        }
        let Some(local) = s.v2.commands.front_mut() else {
            return;
        };
        let token = local.token;
        let cancel = local.cancel.clone();
        let config = s.config.clone();
        let branch = s.projection.branch.clone();
        let rpc = self.rpc.clone();
        match &local.kind {
            LocalKind::Slash { name, words } => {
                let server_compact = name == "compact"
                    && words.is_empty()
                    && s.config.methods.contains("session.context.compact");
                local.compact = server_compact.then(|| ManualCompaction {
                    sent: Arc::default(),
                    branch: branch.clone(),
                });
                let sent = local.compact.as_ref().map(|c| c.sent.clone());
                let (name, words) = (name.clone(), words.clone());
                self.spawn(async move {
                    let (result, through) = if let Some(sent) = sent {
                        #[cfg(feature = "testing")]
                        crate::lookup_gate::pause(&format!("compact:{id}")).await;
                        if !cancel.is_cancelled() && sent.set(true).is_ok() {
                            match crate::commands::compact(&rpc, &id, &branch).await {
                                Ok(end) => (Ok(None), end),
                                Err(error) => (Err(error), None),
                            }
                        } else {
                            (Err(Error::request_cancelled()), None)
                        }
                    } else {
                        let result = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => Err(Error::request_cancelled()),
                            result = crate::commands::run(
                                &rpc, &id, &branch, &config, &name, &words, &cancel
                            ) => result,
                        };
                        (result, None)
                    };
                    Work::PromptV2(id, Action::Command(token, result, through, None))
                });
            }
            LocalKind::Goal {
                control,
                branch: target,
            } => {
                if *target != branch {
                    local.cancel();
                    self.spawn(async move {
                        Work::PromptV2(
                            id,
                            Action::Command(token, Err(Error::request_cancelled()), None, None),
                        )
                    });
                    return;
                }
                let control = control.clone();
                let owner = s.goal.owner;
                self.spawn(async move {
                    let outcome = async {
                        if control.action.driving() {
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return Err(Error::request_cancelled()),
                                result = async {
                                    mcp.ensure(&id).await?;
                                    if let Some(model) = &config.model {
                                        crate::auth::ensure(&rpc, &model.provider_id, &managed)
                                            .await?;
                                    }
                                    Ok::<(), Error>(())
                                } => result?,
                            }
                        }
                        if control.action == ActionName::Resume {
                            let current = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return Err(Error::request_cancelled()),
                                read = super::read_goal_for(true, &rpc, &id, &branch, 0) => read?,
                            };
                            if current.goal.is_none() {
                                return Err(Error::invalid_params());
                            }
                        }
                        if cancel.is_cancelled() {
                            return Err(Error::request_cancelled());
                        }
                        let at = super::change_goal(
                            &rpc,
                            &id,
                            &branch,
                            control.action,
                            control.objective,
                        )
                        .await
                        .map_err(|mut error| {
                            if control.action == ActionName::Resume
                                && error
                                    .data
                                    .as_ref()
                                    .is_some_and(|data| data["nativeAppError"] == "no_goal")
                            {
                                error.code = agent_client_protocol::ErrorCode::INVALID_PARAMS;
                            }
                            error
                        })?;
                        let read = super::read_goal_optional(&rpc, &id, &branch, at).await;
                        Ok(GoalOutcome { owner, at, read })
                    }
                    .await;
                    let (result, goal) = match outcome {
                        Ok(goal) => (Ok(None), Some(goal)),
                        Err(error) => (Err(error), None),
                    };
                    Work::PromptV2(id, Action::Command(token, result, None, goal))
                });
            }
        }
    }

    pub(super) fn drive_v2(&mut self, id: String) -> Result<(), Error> {
        self.interaction_state(&id)?;
        self.drive_prompts_v2(id)
    }

    pub(super) fn drive_prompts_v2(&mut self, id: String) -> Result<(), Error> {
        'drive: loop {
            let rpc = self.rpc.clone();
            let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
                return Ok(());
            };
            if self.recovering
                || !rpc.ready()
                || s.v2
                    .switching
                    .as_ref()
                    .is_some_and(|switch| switch.reconnecting() || switch.refresh)
                || s.removal == Some(Removal::Closed)
            {
                return Ok(());
            }
            let received = s.received_through();
            let v = &mut s.v2;
            for i in (0..v.pending.len()).rev() {
                let (prior, rest) = v.pending.split_at_mut(i);
                let p = &mut rest[0];
                let cancelled = p.cancelled;
                match p.stage {
                    Stage::Queued => {
                        if let Some(mid) = p.key.as_ref().and_then(|key| v.done.get(key)) {
                            let mid = mid.clone();
                            v.finish(i, Ok(mid))?;
                            continue 'drive;
                        }
                        if !cancelled || p.key.is_some() && prior.iter().any(|q| q.key == p.key) {
                            continue;
                        }
                        if !p.sent && p.key.is_none() {
                            v.finish(i, Err(Error::request_cancelled()))?;
                            continue 'drive;
                        }
                    }
                    Stage::Held
                        if cancelled
                            && p.withdraw_failed.is_none()
                            && v.submissions.iter().any(|r| {
                                r.token == p.token
                                    && (!p.input.as_ref().unwrap().unchecked || r.stop.blocking())
                            }) =>
                    {
                        v.want_pending(i);
                        continue;
                    }
                    Stage::Held if p.input.as_ref().unwrap().unchecked => {
                        let token = p.token;
                        if v.stopping(Some(token)) {
                            continue;
                        }
                    }
                    _ => continue,
                }
                let token = Uuid::new_v4();
                let done = CancellationToken::new();
                let op = Operation {
                    id: token,
                    _cancel: done.clone().drop_guard(),
                };
                let sid = v.pending[i].sid(&id);
                v.pending[i].stage = Stage::Reading(op);
                let session = id.clone();
                self.spawn(async move {
                    let result = tokio::select! {
                        biased;
                        _ = done.cancelled() => Ok(Delivery::Aborted),
                        result = lookup(&rpc, &session, &sid) => result,
                    };
                    Work::PromptV2(session, Action::Delivered(token, result))
                });
                continue 'drive;
            }
            for i in 0..v.submissions.len() {
                if !matches!(v.submissions[i].stop, SubmissionStop::Wanted) {
                    continue;
                }
                let token = v.submissions[i].token;
                if v.awaiting_receipt
                    .get(&token)
                    .is_some_and(|r| r.keyed && !r.timed_out)
                    || v.pending.iter().any(|p| {
                        p.token == token
                            && (matches!(p.stage, Stage::Reading(_) | Stage::Retry(_))
                                || p.key.is_some() && matches!(p.stage, Stage::Sending(..)))
                    })
                    || matches!(
                        v.submissions[i].phase,
                        Phase::Released(..) | Phase::Consumed(_)
                    ) && v.submissions.iter().any(|other| {
                        matches!(other.phase, Phase::Queued(..))
                            && other.branch == v.submissions[i].branch
                            && v.pending.iter().any(|p| {
                                p.token == other.token && p.cancelled && p.withdraw_failed.is_none()
                            })
                    })
                {
                    continue;
                }
                let pending_done = v
                    .pending
                    .iter()
                    .find(|p| {
                        p.token == token
                            && p.input.is_some()
                            && matches!(p.stage, Stage::Held | Stage::Retry(_))
                    })
                    .map(|p| p.done.clone());
                let sid = v.submissions[i].sid.clone();
                let op = Uuid::new_v4();
                let done = CancellationToken::new();
                v.submissions[i].stop = SubmissionStop::InFlight {
                    op: Operation {
                        id: op,
                        _cancel: done.clone().drop_guard(),
                    },
                    progress: false,
                };
                let session = id.clone();
                self.spawn(async move {
                    let result = tokio::select! {
                        biased;
                        _ = done.cancelled() => Ok(Delivery::Aborted),
                        result = stop_submission(&rpc, &session, &sid, pending_done) => result,
                    };
                    Work::PromptV2(session, Action::Delivered(op, result))
                });
                continue 'drive;
            }
            let settled = v.awaiting_receipt.values().all(|r| r.timed_out)
                && v.pending.iter().all(|p| p.operation().is_none());
            if settled
                && !v.submissions.iter().any(|r| {
                    matches!(
                        r.stop,
                        SubmissionStop::Wanted | SubmissionStop::InFlight { .. }
                    )
                })
            {
                let mut retry = false;
                for r in &mut v.submissions {
                    if r.stop.blocking() {
                        r.stop = SubmissionStop::Wanted;
                        retry = true;
                    }
                }
                if retry {
                    continue 'drive;
                }
            }
            if let Some((token, request)) = v.next_stop(&id, &s.projection, received) {
                let args = encode_native(request)?;
                let session = id.clone();
                self.spawn(async move {
                    let result = rpc.call("session.stop", args).await.map(drop);
                    Work::PromptV2(session, Action::Stopped(token, result))
                });
                continue;
            }
            if v.switching.is_some() || s.config_delivery != resume::ConfigDelivery::Live {
                return Ok(());
            }
            if s.removal.is_some()
                && self.closing[&id].stage == CloseStage::Waiting
                && settled
                && !v.stopping(None)
                && !v.stops.iter().any(|stop| {
                    matches!(stop.target, StopTarget::Compaction { .. })
                        && (matches!(stop.stage, StopStage::Sent(_)) || stop.awaiting_release())
                })
            {
                if let Some(error) = v
                    .close_error
                    .take()
                    .or_else(|| v.pending.iter().find_map(|p| p.withdraw_failed.clone()))
                {
                    self.finish_close(&id, Err(error))?;
                    continue;
                }
                if v.pending.is_empty() {
                    s.v2.close_report = Some(if s.active_v2() {
                        CloseReport::Running
                    } else {
                        CloseReport::Idle
                    });
                    self.closing.get_mut(&id).unwrap().stage = CloseStage::Sent;
                    return self.close_v2(id);
                }
            }
            if s.removal.is_some()
                || !v.stops.is_empty()
                || v.stopping(None)
                || v.after_fork_configuring
                || !v.after_fork.is_empty()
            {
                return Ok(());
            }
            let Some(i) = v
                .pending
                .iter()
                .position(|p| p.input.is_none() && (!p.cancelled || p.operation().is_some()))
            else {
                return Ok(());
            };
            let (prior, rest) = v.pending.split_at_mut(i);
            let p = &mut rest[0];
            if !matches!(p.stage, Stage::Queued)
                || p.cancelled
                || p.key.is_some() && prior.iter().any(|q| q.key == p.key)
            {
                return Ok(());
            }
            let token = p.token;
            let sid = p.sid(&id);
            let check = p.key.is_some() || p.sent;
            let redirected = p.redirected;
            let blocks = p.blocks.clone();
            let goal = p.goal.clone();
            let branch = s.projection.branch.clone();
            let config = s.config.clone();
            let abort = CancellationToken::new();
            let sent = Arc::new(OnceLock::new());
            p.stage = Stage::Sending(sent.clone(), abort.clone());
            if !v.submissions.iter().any(|r| r.token == token) {
                v.submissions
                    .push(Submission::new(token, sid.clone(), branch.clone()));
            }
            let managed = self.managed();
            let mcp = self.mcp.clone();
            self.spawn(async move {
                let result = async {
                    if check {
                        let found = receipts::lookup_after_reload(&rpc, &id, &sid).await?;
                        if !matches!(found, Delivery::Missing) || abort.is_cancelled() {
                            return Ok(found);
                        }
                        #[cfg(feature = "testing")]
                        crate::lookup_gate::pause(&id).await;
                    }
                    if let Some((control, branch)) = goal {
                        return Ok(Delivery::Command(LocalKind::Goal { control, branch }));
                    }
                    if let [Block::Text(t)] = blocks.as_slice()
                        && let Some((name, words)) = crate::commands::parse_text(&t.text)
                    {
                        return Ok(Delivery::Command(LocalKind::Slash {
                            name: name.into(),
                            words: words.into(),
                        }));
                    }
                    let prepare = async {
                        mcp.ensure(&id).await?;
                        if let Some(model) = config.model {
                            crate::auth::ensure(&rpc, &model.provider_id, &managed).await?;
                        }
                        let parts = crate::content::parse_v2(
                            blocks,
                            config.methods.contains("attachment.put"),
                        )?;
                        crate::content::upload(
                            &rpc,
                            &id,
                            parts,
                            config.methods.contains("session.sources"),
                        )
                        .await
                    };
                    let user = tokio::select! {
                        biased;
                        _ = abort.cancelled() => return Ok(Delivery::Aborted),
                        user = prepare => match user {
                            Ok(user) => user,
                            Err(e) => return Ok(Delivery::Rejected(e)),
                        },
                    };

                    submit(&rpc, &id, &sid, &branch, user, &sent, redirected).await
                }
                .await;
                Work::PromptV2(id, Action::Delivered(token, result))
            });
            return Ok(());
        }
    }
    pub(super) fn action_v2(&mut self, id: String, action: Action) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        let received = s.received_through();
        let v = &mut s.v2;
        let mut notify = |update| {
            if let Some(pending) = self.resumes.get_mut(&id) {
                return pending.update(update, None);
            }
            self.outbox.notify(
                &self.cx,
                "session/update",
                encode_native(v2::UpdateSessionNotification::new(id.clone(), update))?,
            )
        };

        match action {
            Action::Command(token, result, through, goal) => {
                if v.commands.front().is_none_or(|local| local.token != token) {
                    return Ok(());
                }
                let local = v.commands.pop_front().unwrap();
                let sent = local
                    .compact
                    .as_ref()
                    .filter(|c| c.sent.get() == Some(&true));
                let mut output = None;
                let compact_cmd =
                    matches!(&local.kind, LocalKind::Slash { name, .. } if name == "compact");
                let reason = if sent.is_none() && local.cancel.is_cancelled() {
                    v2::StopReason::Cancelled
                } else {
                    match result {
                        Ok(message) => {
                            output = message.map(|text| {
                                v2::SessionUpdate::AgentMessage(
                                    v2::AgentMessage::new(Uuid::new_v4().to_string())
                                        .content(vec![Block::Text(v2::TextContent::new(text))]),
                                )
                            });
                            v2::StopReason::EndTurn
                        }
                        Err(e)
                            if compact_cmd
                                && match e.data.as_ref().and_then(|d| d["nativeAppError"].as_str())
                                {
                                    Some("compaction_cancelled" | "session_closed") => true,
                                    Some("compaction_failed") => false,
                                    _ => {
                                        sent.is_some()
                                            && v.command_cancelled(&local, s.removal.is_some())
                                    }
                                } =>
                        {
                            v2::StopReason::Cancelled
                        }
                        Err(e) => activity::failure(
                            &e.message,
                            e.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED,
                        ),
                    }
                };
                if let Some(compact) = sent {
                    if let Some(end) = through {
                        v.observe_through(compact.branch.clone(), end);
                    }
                    v.compact_reply(token, through);
                }
                let idle = s.settle_v2(reason);
                if let Some(goal) = goal
                    && s.goal.owner == goal.owner
                {
                    if goal.read.is_none() {
                        s.goal.dirty = s.goal.dirty.max(goal.at);
                    }
                    self.goal_read(&id, goal.read)?;
                }
                for update in output.into_iter().chain(idle) {
                    if let Some(pending) = self.resumes.get_mut(&id) {
                        pending.update(update, None)?;
                    } else {
                        self.update_v2(&id, update)?;
                    }
                }
                self.start_command(id.clone());
            }
            Action::Cancel(token) => {
                if let Some(i) = v.pending.iter().position(|p| p.token == token) {
                    v.pending[i].cancel();
                    v.want_pending(i);
                }
            }
            Action::Stopped(token, result) => {
                if let Some(i) = v
                    .stops
                    .iter()
                    .position(|stop| matches!(stop.stage, StopStage::Sent(id) if id == token))
                {
                    let stop = v.stops.remove(i);
                    if self.rpc.ready()
                        && s.removal.is_none()
                        && let Some((branch, turn)) = stop.turn()
                    {
                        if result.is_err() {
                            self.reopen_interactions(&id, |request| {
                                request.foreground(&id, branch, turn)
                            });
                        } else if s.active_turn() != Some((branch, turn)) {
                            self.questions(&id);
                        }
                    }
                }
            }
            Action::Retry(op) => {
                if let Some(p) = v
                    .pending
                    .iter_mut()
                    .find(|p| matches!(p.stage, Stage::Retry(t) if t == op))
                {
                    p.stage = Stage::Held;
                }
            }
            Action::Delivered(op, mut result) => {
                let mut stopped_pending = None;
                if let Some(row) = v.submissions.iter().position(|r| {
                    matches!(&r.stop, SubmissionStop::InFlight { op: stop, .. } if stop.id == op)
                }) {
                    if matches!(&result, Err(e) if !degradable(e))
                        || matches!(result, Ok(Delivery::Aborted))
                    {
                        return Ok(());
                    }
                    let r = &mut v.submissions[row];
                    let token = r.token;
                    stopped_pending = v.pending.iter().position(|p| {
                        p.token == token
                            && p.input.is_some()
                            && matches!(p.stage, Stage::Held | Stage::Retry(_))
                    });
                    let found = match &result {
                        Ok(Delivery::Found(receipt)) => receipt.state.as_ref(),
                        _ => None,
                    };
                    let live = v.pending.iter().any(|p| p.token == token);
                    let released = matches!(r.phase, Phase::Released(..) | Phase::Consumed(_));
                    result = match result {
                        Ok(Delivery::Removed(_)) => {
                            let stopped = v.submissions.remove(row);
                            if let Ok(Delivery::Removed(Some(sequence))) = result {
                                v.stop_progress(&stopped.branch, sequence, None);
                            }
                            result
                        }
                        _ if matches!(r.phase, Phase::Finished)
                            || found == Some(&Disposition::Deleted) =>
                        {
                            v.submissions.remove(row);
                            Ok(Delivery::Removed(None))
                        }
                        Ok(Delivery::Missing | Delivery::Found(_)) if released || live => {
                            let progressed = matches!(
                                r.stop,
                                SubmissionStop::InFlight { progress: true, .. }
                            );
                            r.stop = if !matches!(r.phase, Phase::Consumed(_)) && progressed {
                                SubmissionStop::Wanted
                            } else {
                                SubmissionStop::Unconfirmed { retry_on_close: false }
                            };
                            if matches!(result, Ok(Delivery::Missing)) {
                                if let Some(i) = stopped_pending && !progressed {
                                    v.pending[i].input.as_mut().unwrap().unchecked = true;
                                    self.retry_read(id.clone(), i);
                                }
                                return self.drive_v2(id);
                            }
                            result
                        }
                        other => {
                            if released || live {
                                r.stop = SubmissionStop::Idle;
                            } else {
                                v.submissions.remove(row);
                            }
                            Ok(other.unwrap_or_else(|e| Delivery::FailedWithdrawal(e, true)))
                        }
                    };
                }
                let pending = v.pending.iter().position(|p| p.operation() == Some(op));
                let early = v.awaiting_receipt.remove(&op);
                let sending = pending.map(|i| &v.pending[i]).filter(|p| {
                    p.written() && (p.key.is_none() || matches!(p.stage, Stage::Sending(..)))
                });
                let keyed = early
                    .as_ref()
                    .map(|r| r.keyed)
                    .or_else(|| sending.map(|p| p.key.is_some()));
                if let Some(keyed) = keyed {
                    if let Ok(Delivery::Submitted(r)) = &result
                        && r.inserted
                    {
                        for warning in &r.warnings {
                            notify(v2::SessionUpdate::Notice(
                                v2::Notice::new(
                                    v2::NoticeSeverity::Warning,
                                    "Message submitted with a warning",
                                )
                                .description(warning.message.clone()),
                            ))?;
                        }
                    }
                    match &result {
                        Ok(Delivery::Submitted(r) | Delivery::Found(r)) if r.inserted || !keyed => {
                            let input = early
                                .and_then(|r| r.input)
                                .unwrap_or_else(|| r.input().to_owned());
                            v.submitted.insert(input);
                        }
                        Ok(
                            Delivery::Submitted(_)
                            | Delivery::Refused(_)
                            | Delivery::Rejected(_)
                            | Delivery::Redirect(_),
                        ) if early.is_some() && !v.pending.iter().any(|p| p.token == op) => {
                            v.finish_submission(op);
                        }
                        Ok(Delivery::Found(_) | Delivery::Missing) | Err(_)
                            if s.removal.is_some() && keyed =>
                        {
                            v.close_error = Some(busy());
                        }
                        _ => {}
                    }
                }
                let Some(i) = stopped_pending.or(pending) else {
                    if s.removal.is_some()
                        && matches!(result, Ok(Delivery::Submitted(_) | Delivery::Found(_)))
                    {
                        v.stop_owned(&s.projection, Some(op));
                    }
                    return self.drive_v2(id);
                };
                if let Ok(Delivery::Found(r) | Delivery::Submitted(r)) = &result
                    && let Some(next) = &r.replaced_by
                {
                    v.replace_input(&r.event.id, next);
                    if let Some(input) = &v.pending[i].input
                        && input.id != r.event.id
                        && input.id != *next
                    {
                        let previous = input.id.clone();
                        v.replace_input(&previous, next);
                    }
                }
                let p = &mut v.pending[i];
                let token = p.token;
                p.sent = p.written();
                let cancelled = p.cancelled;
                let submitted = matches!(result, Ok(Delivery::Submitted(_)));
                match result {
                    Err(e) | Ok(Delivery::Rejected(e)) if !degradable(&e) => return Ok(()),
                    Ok(Delivery::Rejected(e)) if !cancelled || p.key.is_none() => {
                        v.finish(i, Err(e))?
                    }
                    Ok(Delivery::Refused(e)) if !cancelled => v.finish(i, Err(e))?,
                    Ok(Delivery::Rejected(_) | Delivery::Refused(_)) => {
                        v.finish(i, Err(Error::request_cancelled()))?
                    }
                    Ok(Delivery::Aborted) => p.stage = Stage::Queued,
                    Ok(Delivery::Redirect(_)) if cancelled => {
                        v.finish(i, Err(Error::request_cancelled()))?
                    }
                    Ok(Delivery::Command(..))
                        if cancelled
                            || s.removal == Some(Removal::Closed)
                            || s.config_delivery != resume::ConfigDelivery::Live =>
                    {
                        p.stage = Stage::Queued
                    }
                    Ok(Delivery::Command(kind)) => {
                        let token = p.token;
                        let echo = matches!(kind, LocalKind::Slash { .. });
                        let local = Local {
                            compact: None,
                            token,
                            kind,
                            cancel: CancellationToken::new(),
                        };
                        let mid = local.token.to_string();
                        let update = echo.then(|| {
                            v2::SessionUpdate::UserMessage(
                                v2::UserMessage::new(mid.clone())
                                    .content(std::mem::take(&mut v.pending[i].blocks)),
                            )
                        });
                        let active = s.active_v2();
                        s.v2.commands.push_back(local);
                        let first = s.v2.commands.len() == 1;
                        if let Some(running) = s.waiting_v2(false) {
                            notify(running)?;
                        }
                        if let Some(update) = update {
                            notify(update)?;
                        }
                        s.v2.submissions.retain(|r| r.token != token);
                        s.v2.finish(i, Ok(mid))?;
                        if !active && let Some(update) = s.snapshot(None) {
                            notify(update)?;
                        }
                        if first {
                            self.start_command(id.clone());
                        }
                        return self.drive_v2(id);
                    }
                    Ok(Delivery::Redirect(branch)) => {
                        p.stage = Stage::Queued;
                        p.redirected = true;
                        p.sent = false;
                        v.submissions.retain(|r| r.token != token);
                        if branch != s.projection.branch
                            && v.switching.is_none()
                            && s.removal.is_none()
                        {
                            if s.config_delivery != resume::ConfigDelivery::Live {
                                v.destination = Some(resume::Destination::new(branch));
                            } else {
                                self.begin_switch(id, Some(branch));
                            }
                            return Ok(());
                        }
                    }
                    Ok(Delivery::Removed(_)) => v.finish(i, Err(Error::request_cancelled()))?,
                    Ok(Delivery::Found(r) | Delivery::Submitted(r)) => {
                        let mid = r.input().to_owned();
                        match r.state {
                            Some(Disposition::Deleted)
                                if p.key.is_some()
                                    && p.input.is_none()
                                    && (!p.sent || submitted && !cancelled) =>
                            {
                                p.sent = false;
                                p.attempt += 1;
                                p.stage = Stage::Queued;
                                v.submissions.retain(|r| r.token != token);
                            }
                            Some(Disposition::Deleted) => {
                                v.finish(i, Err(Error::request_cancelled()))?
                            }
                            Some(Disposition::Released) => {
                                if (!p.sent && p.input.is_none())
                                    || (submitted && p.key.is_some() && !r.inserted)
                                {
                                    v.submissions
                                        .retain_mut(|row| row.token != token || row.finish());
                                } else if let Some(row) =
                                    v.submissions.iter_mut().find(|row| row.token == token)
                                {
                                    row.branch.clone_from(&r.branch_id);
                                    row.phase.release(&mid, r.event.sequence);
                                }
                                if r.branch_id == s.projection.branch {
                                    let unseen =
                                        (p.sent || p.input.is_some()) && !v.seen.contains_key(&mid);
                                    if unseen
                                        && r.replaced_by.is_none()
                                        && v.activity.echoed.insert(mid.clone())
                                    {
                                        let message = v2::UserMessage::new(mid.clone())
                                            .content(std::mem::take(&mut p.blocks));
                                        if self.declarations.fork_at_turn {
                                            v.activity.user_messages.insert(mid.clone());
                                        }
                                        notify(v2::SessionUpdate::UserMessage(message))?;
                                    }
                                    v.wait_for_release(&r, unseen, received, i);
                                }
                                v.finish(i, Ok(mid))?;
                                if s.removal.is_some() {
                                    v.stop_owned(&s.projection, Some(token));
                                }
                            }
                            _ => {
                                let origin = if r.replaced_by.is_some() {
                                    Origin::Replacement
                                } else if r.inserted {
                                    Origin::Inserted
                                } else {
                                    Origin::Existing
                                };
                                if !v.submissions.iter().any(|row| row.token == token) {
                                    v.submissions.push(Submission::new(
                                        token,
                                        p.sid(&id),
                                        r.branch_id.clone(),
                                    ));
                                }
                                v.bind(i, r.branch_id, mid, origin)?
                            }
                        }
                    }
                    Ok(Delivery::Missing) if p.input.is_none() && !p.sent => {
                        v.finish(i, Err(Error::request_cancelled()))?
                    }
                    Ok(Delivery::FailedWithdrawal(e, unchecked)) => {
                        p.withdraw_failed = Some(e);
                        let input = p.input.as_mut().unwrap();
                        input.unchecked = unchecked
                            || std::mem::take(&mut p.recheck)
                            || v.seen.contains_key(&input.id);
                        p.stage = Stage::Held;
                        if input.unchecked {
                            self.retry_read(id.clone(), i);
                        }
                    }
                    Err(_) | Ok(Delivery::Missing) if p.input.is_some() => {
                        p.input.as_mut().unwrap().unchecked = true;
                        p.stage = Stage::Held;
                        if !cancelled
                            || p.withdraw_failed.is_some()
                            || !v.submissions.iter().any(|r| {
                                r.token == token
                                    && !matches!(r.stop, SubmissionStop::Unconfirmed { .. })
                            })
                        {
                            self.retry_read(id.clone(), i);
                        } else {
                            v.want_pending(i);
                        }
                    }
                    other => {
                        let e = match other {
                            Err(e) if !p.sent => e,
                            _ => submission_unknown(&id, &p.sid(&id)),
                        };
                        if s.removal.is_some() {
                            v.close_error = Some(e.clone());
                        }
                        v.settle(i, Err(e), v.pending[i].sent)?;
                    }
                }
            }
        }
        self.drive_v2(id)
    }
    fn retry_read(&mut self, id: String, i: usize) {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) else {
            unreachable!()
        };
        let op = Uuid::new_v4();
        s.v2.pending[i].stage = Stage::Retry(op);
        self.spawn(async move {
            tokio::time::sleep(RETRY).await;
            Work::PromptV2(id, Action::Retry(op))
        });
    }
}
