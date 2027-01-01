mod activity;
mod receipts;
pub(super) mod subagents;
pub(super) mod tools;
use super::*;
pub(crate) use activity::Live;
pub(super) use activity::{ImageRead, InteractionChange};
use dim_agent_types::InputMode;
use receipts::{Disposition, Receipt, lookup, stop_submission, submit};
use sha2::{Digest, Sha256};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;
use v2::ContentBlock as Block;

const RELOAD: &str =
    "The conversation changed elsewhere. Reload this session from the start to continue.";

pub(super) fn conversation_changed(id: &str) -> Error {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Changed<'a> {
        code: &'static str,
        session_id: &'a str,
    }
    Error::new(-32001, RELOAD).data(
        serde_json::to_value(Changed {
            code: "conversation_changed",
            session_id: id,
        })
        .unwrap(),
    )
}

#[derive(Default)]
enum View {
    Current(String),
    Changed,
    #[default]
    Stale,
}

pub(super) fn cancellation_warning() -> v2::SessionUpdate {
    v2::SessionUpdate::Notice(v2::Notice::new(
        v2::NoticeSeverity::Warning,
        "Cancellation could not be confirmed and the turn may still be running.",
    ))
}

#[derive(Default)]
struct BranchProgress {
    turn_at: u64,
    turn_unverified: bool,
    turn: Option<String>,
    manual_at: u64,
    pending_manual: Option<u64>,
    compacting: HashMap<u64, u64>,
}

impl BranchProgress {
    fn manual(&self) -> Option<u64> {
        self.compacting
            .values()
            .copied()
            .max()
            .or(self.pending_manual)
    }

    fn observe(&mut self, event: &Event) {
        match &event.content {
            EventContent::TurnStart(start) if event.sequence > self.turn_at => {
                self.turn_at = event.sequence;
                self.turn_unverified = false;
                self.turn = Some(start.turn_id.clone());
            }
            EventContent::TurnEnd(_) if event.sequence > self.turn_at => {
                self.turn_at = event.sequence;
                self.turn_unverified = false;
                self.turn = None;
            }
            _ if event.sequence <= self.manual_at => {}
            EventContent::Compact => {
                self.pending_manual = Some(event.sequence);
                self.manual_at = event.sequence;
            }
            EventContent::CompactionStart(start)
                if start.trigger == dim_agent_types::CompactionTrigger::Manual =>
            {
                let command = start
                    .command
                    .or(self.pending_manual.take())
                    .unwrap_or(event.sequence);
                self.compacting.insert(event.sequence, command);
                self.manual_at = event.sequence;
            }
            EventContent::Compaction(end) => {
                self.finish_manual(event.sequence, end.start, end.command);
            }
            EventContent::CompactionSummary(end) => {
                self.finish_manual(event.sequence, end.start, None);
            }
            _ => {}
        }
    }

    fn finish_manual(&mut self, at: u64, start: Option<u64>, command: Option<u64>) {
        if let Some(start) = start {
            self.compacting.remove(&start);
        }
        if command == self.pending_manual {
            self.pending_manual = None;
        }
        self.manual_at = at;
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) directories: Option<DirectoryNotice>,
    branches: HashMap<String, BranchProgress>,
    cancellation_warnings: Vec<FailedStop>,
    view: View,
    pub(super) activity: activity::Activity,
    pub(super) live: activity::Live,
    pub(super) compactions: std::collections::BTreeMap<String, v2::CompactionUpdate>,
    pub(super) interrupted: tools::Interrupted,
    pub(super) config_options: Vec<v2::SessionConfigOption>,
    pub(super) available_commands: Vec<v2::AvailableCommand>,
    pub(super) tools: tools::Tools,
    pub(super) subagents: subagents::Subagents,
    pub(super) switching: Option<resume::Switch>,
    pub(super) after_fork: std::collections::VecDeque<(UntypedMessage, Responder)>,
    pub(super) after_fork_configuring: bool,
    pub(super) delivery: resume::Delivery,
    pub(super) default_through: u64,
    pub(super) selected: Option<(u64, String)>,
    pub(super) switch_pending: bool,
    pub(super) submitted: HashSet<String>,
    pub(super) turn_inputs: Vec<String>,
    pub(super) turn_opening: bool,
    writes: HashMap<Uuid, SentWrite>,
    known_through: HashMap<String, Arc<AtomicU64>>,
    commands: std::collections::VecDeque<Local>,
    pending: Vec<Pending>,
    done: HashMap<v2::IdempotencyKey, String>,
    seen: HashMap<String, Notice>,
    submissions: agent_client_protocol::schema::IndexMap<String, Submission>,
    stops: Vec<Stop>,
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

enum StopStage {
    Waiting(HashSet<Uuid>),
    Sent(Uuid),
    Recovering,
}

#[derive(PartialEq)]
enum FailedStop {
    Turn(String, String),
    Submission(String),
}

struct Stop {
    warned: bool,
    branch: String,
    target: StopTarget,
    stage: StopStage,
}

impl Stop {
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
    Slash { name: String, words: String },
    Goal(crate::lody::Action),
}

struct Local {
    token: Uuid,
    kind: LocalKind,
    branch: String,
    write: Arc<Mutation>,
    cancel: CancellationToken,
}

pub(crate) struct GoalOutcome {
    owner: u64,
    at: u64,
    read: Option<GoalRead>,
}

impl Local {
    fn sent_change(&self) -> bool {
        self.write.sent.get() == Some(&true) && self.sent_compaction(&self.branch).is_none()
    }

    fn cancel(&self) {
        if !*self.write.sent.get_or_init(|| false) || self.sent_compaction(&self.branch).is_none() {
            self.cancel.cancel();
        }
    }

    fn invalidate(&self) {
        if !*self.write.sent.get_or_init(|| false) {
            self.cancel.cancel();
        }
    }

    fn sent_compaction(&self, branch: &str) -> Option<Uuid> {
        (self.branch == branch
            && matches!(&self.kind, LocalKind::Slash { name, .. } if name == "compact")
            && self.write.sent.get() == Some(&true))
        .then_some(self.token)
    }
}

enum Notice {
    Released(u64),
    Deleted(Option<(String, u64)>),
}

struct SentWrite {
    sid: String,
    keyed: bool,
    sent: Arc<OnceLock<bool>>,
    timed_out: bool,
}

struct Pending {
    token: Uuid,
    sid: String,
    key: Option<v2::IdempotencyKey>,
    attempt: u32,
    blocks: Vec<Block>,
    goal: Option<crate::lody::Action>,
    replies: Vec<Responder>,
    done: CancellationToken,
    stage: Stage,
    cancelled: bool,
    sent: bool,
    recheck: bool,
    branch: Option<String>,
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
    Consumed(String, u64),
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

    fn latest(&self) -> Option<&str> {
        match self {
            Self::Consumed(id, _) => Some(id),
            _ => self.input(),
        }
    }

    fn release(&mut self, id: &str, through: u64) {
        if matches!(self, Self::Unbound | Self::Queued(..)) {
            *self = Self::Released(id.to_owned(), through);
        }
    }
}

struct Submission {
    owned: bool,
    uncertain: bool,
    superseded: HashSet<String>,
    branch: String,
    phase: Phase,
    progress_through: u64,
    stop: SubmissionStop,
    stop_warned: bool,
}
impl Submission {
    fn new(branch: String) -> Self {
        Self {
            owned: false,
            uncertain: false,
            superseded: HashSet::new(),
            branch,
            phase: Phase::Unbound,
            progress_through: 0,
            stop: SubmissionStop::Idle { failed: false },
            stop_warned: false,
        }
    }

    fn progress(&mut self, sequence: u64) {
        if sequence <= self.progress_through
            || matches!(
                self.phase,
                Phase::Consumed(..) | Phase::TurnEnded | Phase::Finished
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

    fn replace(&mut self, next: &str, at: u64) {
        if let Phase::Queued(id, last) = &mut self.phase
            && id != next
            && !self.superseded.contains(next)
        {
            self.superseded
                .insert(std::mem::replace(id, next.to_owned()));
            *last = (*last).max(at);
        }
    }

    fn receipt(&mut self, r: &Receipt, queried: Option<&str>) {
        let mid = r.input();
        if matches!(self.phase, Phase::Unbound) {
            self.branch.clone_from(&r.branch_id);
            self.phase = Phase::Queued(mid.to_owned(), r.event.sequence);
        }
        if r.replaced_by.is_some() && queried.is_some() && self.phase.input() == queried {
            self.superseded.insert(r.event.id.clone());
            self.replace(mid, r.event.sequence);
        }
        if self.phase.input() == Some(mid) {
            match r.state {
                Some(Disposition::Deleted) => self.phase = Phase::Finished,
                Some(Disposition::Released) => self.phase.release(mid, r.event.sequence),
                _ => {}
            }
        }
    }

    fn request_stop(&mut self) {
        if matches!(self.stop, SubmissionStop::Idle { .. }) {
            self.stop_warned = false;
            self.stop = SubmissionStop::Wanted;
        }
    }
}
enum SubmissionStop {
    Idle { failed: bool },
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
    Prepared(UserInput),
    Changed,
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
    Delivered(Uuid, Option<String>, Result<Delivery, Error>),
    Retry(Uuid),
}
pub(crate) enum Delivery {
    Prepared(UserInput),
    Found(Receipt),
    Submitted(Receipt),
    Rejected(Error),
    Refused(Error),
    Changed,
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
    fn input_mode(&self, branch: &str, agent: Option<&str>) -> Option<InputMode> {
        if agent.is_none_or(|id| id.is_empty() || id.starts_with("external:"))
            || !self
                .branches
                .get(branch)
                .is_some_and(|b| b.turn.is_some() && !b.turn_unverified && b.manual().is_none())
        {
            return Some(InputMode::Queue);
        }
        for local in self.commands.iter().filter(|local| local.branch == branch) {
            if let LocalKind::Slash { name, words } = &local.kind
                && (name == "usage" || words.is_empty() && matches!(name.as_str(), "loop" | "goal"))
            {
                continue;
            }
            local.write.sent.get()?;
            if local.sent_compaction(branch).is_some() {
                return None;
            }
        }
        Some(InputMode::Steer)
    }

    pub(super) fn observe_progress(&mut self, notice: &EventNotice) {
        if matches!(
            notice.event.content,
            EventContent::TurnStart(_)
                | EventContent::TurnEnd(_)
                | EventContent::Compact
                | EventContent::CompactionStart(_)
                | EventContent::Compaction(_)
                | EventContent::CompactionSummary(_)
        ) {
            self.branches
                .entry(notice.branch_id.clone())
                .or_default()
                .observe(&notice.event);
        }
    }

    pub(super) fn restart(&mut self) {
        if self.directories.is_some() {
            self.directories = Some(DirectoryNotice::Lost);
        }
        self.stops
            .retain(|stop| matches!(stop.target, StopTarget::Turn(_)));
        for progress in self.branches.values_mut() {
            progress.pending_manual = None;
            progress.compacting.clear();
        }
    }

    pub(super) fn adopt_progress(&mut self, projection: &Projection) {
        let progress = self.branches.entry(projection.branch.clone()).or_default();
        if projection.through >= progress.turn_at {
            progress.turn_at = projection.through;
            progress.turn_unverified = false;
            progress.turn.clone_from(&projection.turn);
        }
        if projection.through >= progress.manual_at {
            progress.manual_at = projection.through;
            progress.pending_manual = self.activity.pending_manual;
            progress.compacting = self
                .activity
                .compacting
                .iter()
                .filter_map(|(&start, active)| Some((start, active.manual?)))
                .collect();
        }
    }

    pub(super) fn viewed(&self) -> Option<&str> {
        match &self.view {
            View::Current(branch) => Some(branch),
            _ => None,
        }
    }

    pub(super) fn bind_view(&mut self, branch: &str) {
        self.view = View::Current(branch.to_owned());
    }

    pub(super) fn select_branch(&mut self, branch: &str, through: u64) {
        if self.selected.as_ref().is_none_or(|(at, _)| *at <= through) {
            self.selected = Some((through, branch.to_owned()));
        }
    }

    pub(super) fn selected_branch(&self) -> Option<&str> {
        self.selected.as_ref().map(|(_, branch)| branch.as_str())
    }

    pub(super) fn observe_default(&mut self, branch: &str) {
        if self.viewed().is_some_and(|viewed| viewed != branch) {
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.view = View::Changed;
        for local in &self.commands {
            local.invalidate();
        }
        for pending in &mut self.pending {
            pending.branch = None;
            pending.abort_preparation();
        }
    }

    pub(super) fn view_notice(&mut self) -> Option<v2::SessionUpdate> {
        if !matches!(self.view, View::Changed) {
            return None;
        }
        self.view = View::Stale;
        Some(v2::SessionUpdate::Notice(v2::Notice::new(
            v2::NoticeSeverity::Warning,
            RELOAD,
        )))
    }

    fn want_pending(&mut self, i: usize) {
        let p = &self.pending[i];
        if let Some(r) = self.submissions.get_mut(&p.sid)
            && matches!(r.stop, SubmissionStop::Idle { failed: false })
            && (p.written() || p.input.is_some())
        {
            r.request_stop();
        }
    }

    fn stopping(&self) -> bool {
        self.submissions.values().any(|r| r.stop.blocking())
    }

    fn prune(&mut self) {
        self.submissions.retain(|sid, r| {
            if matches!(r.stop, SubmissionStop::InFlight { .. })
                || self
                    .cancellation_warnings
                    .iter()
                    .any(|failed| matches!(failed, FailedStop::Submission(id) if id == sid))
            {
                return true;
            }
            let writing = self.writes.values().any(|w| &w.sid == sid);
            match r.phase {
                Phase::TurnEnded | Phase::Finished => false,
                Phase::Unbound | Phase::Released(..) => writing || r.owned || r.uncertain,
                Phase::Consumed(..) => {
                    writing
                        || (r.owned || r.uncertain)
                            && !matches!(r.stop, SubmissionStop::Idle { .. })
                }
                Phase::Queued(..) => true,
            }
        });
    }

    pub(super) fn recheck(&mut self) {
        for p in &mut self.pending {
            match p.stage {
                Stage::Held | Stage::Retry(_)
                    if self
                        .submissions
                        .get(&p.sid)
                        .is_some_and(|r| matches!(r.stop, SubmissionStop::InFlight { .. })) =>
                {
                    p.recheck = true;
                }
                Stage::Held | Stage::Retry(_) => {
                    p.input.as_mut().unwrap().unchecked = true;
                    p.stage = Stage::Held;
                }
                Stage::Sending(..) | Stage::Reading(_) => p.recheck = true,
                Stage::Queued | Stage::Prepared(_) | Stage::Changed => {}
            }
        }
    }

    fn retire_compaction_stops_through(&mut self, branch: &str, through: u64) {
        self.discard_compaction_stop(branch, |operation| operation.is_none_or(|id| id <= through));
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

    pub(super) fn observe_through(&mut self, branch: String, through: u64) {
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
        self.observe_stop_events(branch, &events);
        Ok(events)
    }

    pub(super) fn observe_stop_events(&self, branch: &str, events: &[Event]) {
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
        let switching = self.switching.is_some() || self.switch_pending;
        let manual = self.activity.manual().or(self.activity.pending_manual);
        let cmd = self
            .commands
            .front()
            .and_then(|local| local.sent_compaction(&projection.branch));
        let mut stopping_command = false;
        self.stops.retain(|stop| {
            if matches!(stop.stage, StopStage::Recovering)
                && let StopTarget::Turn(turn) = &stop.target
            {
                return switching
                    || self
                        .branches
                        .get(&stop.branch)
                        .and_then(|b| b.turn.as_ref())
                        == Some(turn);
            }
            let StopTarget::Compaction { operation, command } = stop.target else {
                return true;
            };
            let local = cmd.is_some() && cmd == command;
            if matches!(stop.stage, StopStage::Sent(_)) {
                stopping_command |= local;
                return true;
            }
            if switching {
                return true;
            }
            if stop.branch != projection.branch || projection.turn.is_some() {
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
            StopStage::Recovering if switching => false,
            _ if defer_compaction && matches!(stop.target, StopTarget::Compaction { .. }) => false,
            _ if matches!(stop.target, StopTarget::Compaction { .. })
                && self
                    .submissions
                    .values()
                    .any(|r| r.branch == stop.branch && r.stop.blocking()) =>
            {
                false
            }
            StopStage::Recovering => true,
            StopStage::Waiting(waiting) => !self.pending.iter().any(|p| {
                waiting.contains(&p.token)
                    && p.withdraw_failed.is_none()
                    && p.queued_on(&stop.branch)
            }),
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
        self.tools.disconnected();
        self.switching = None;
        for progress in self.branches.values_mut() {
            progress.turn_unverified = true;
        }
        self.live.clear();
        self.after_fork_configuring = false;
        self.reset_turn();
        for w in self.writes.drain().map(|(_, w)| w) {
            if *w.sent.get_or_init(|| false)
                && let Some(r) = self.submissions.get_mut(&w.sid)
            {
                r.uncertain = true;
                r.owned |= !w.keyed;
            }
        }
        for local in self.commands.drain(..) {
            local.cancel();
        }
        self.close_error = None;
        self.seen.clear();
        for r in self.submissions.values_mut() {
            if matches!(
                r.stop,
                SubmissionStop::InFlight { .. } | SubmissionStop::Unconfirmed { .. }
            ) {
                r.stop = SubmissionStop::Wanted;
            }
        }
        self.prune();
        self.stops.retain_mut(|stop| {
            if matches!(stop.stage, StopStage::Sent(_)) {
                if matches!(stop.target, StopTarget::Compaction { .. }) {
                    return false;
                }
                stop.stage = StopStage::Recovering;
            }
            !matches!(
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
            let p = &mut self.pending[i];
            let row = self.submissions.get_mut(&p.sid);
            let stopping = row
                .as_ref()
                .is_some_and(|r| matches!(r.stop, SubmissionStop::InFlight { .. }));
            let input = p.input.as_mut().unwrap();
            match notice {
                Notice::Released(through) => {
                    let id = input.id.clone();
                    if let Some(r) = row {
                        r.phase.release(&id, through);
                    }
                    return self.finish(i, Ok(id));
                }
                Notice::Deleted(Some((next, at))) => {
                    if let Some(r) = row {
                        r.replace(&next, at);
                        if r.superseded.contains(&next) {
                            return Ok(());
                        }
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

    pub(super) fn for_snapshot(&mut self, branch: &str) -> Self {
        let mut state = Self {
            interrupted: self.tools.interrupted(),
            ..Self::default()
        };
        let known = self.known_through.entry(branch.into()).or_default();
        state.known_through.insert(branch.into(), known.clone());
        state
            .submissions
            .extend(self.submissions.iter().map(|(sid, r)| {
                (
                    sid.clone(),
                    Submission {
                        owned: r.owned
                            || self
                                .writes
                                .values()
                                .any(|w| !w.keyed && w.sid == *sid && w.sent.get() == Some(&true)),
                        uncertain: r.uncertain,
                        superseded: r.superseded.clone(),
                        branch: r.branch.clone(),
                        phase: r.phase.clone(),
                        progress_through: r.progress_through,
                        stop: SubmissionStop::Idle { failed: false },
                        stop_warned: false,
                    },
                )
            }));
        state
            .submitted
            .extend(self.submissions.values().filter_map(|r| {
                let id = r.phase.input()?;
                self.submitted.get(id).cloned()
            }));
        state
    }

    fn stop_progress(&mut self, branch: &str, sequence: u64, deleted: Option<&str>) {
        for r in self.submissions.values_mut() {
            if r.branch == branch && (deleted.is_none() || r.phase.input() != deleted) {
                r.progress(sequence);
            }
        }
    }

    pub(super) fn retire_consumed(&mut self, branch: &str, through: u64) {
        for r in self.submissions.values_mut() {
            if r.branch == branch && matches!(r.phase, Phase::Consumed(_, at) if at <= through) {
                r.phase = Phase::TurnEnded;
            }
        }
    }

    pub(super) fn snapshot_pending(&mut self, branch: &str, through: u64, ids: &HashSet<&str>) {
        for r in self.submissions.values_mut() {
            if r.branch == branch
                && let Phase::Released(id, at) = &r.phase
                && *at <= through
                && !ids.contains(id.as_str())
            {
                r.phase = Phase::Finished;
            }
        }
    }

    pub(super) fn end_branch(&mut self, branch: &str) {
        for r in self.submissions.values_mut() {
            if r.branch == branch && !matches!(r.phase, Phase::TurnEnded) {
                r.phase = Phase::Finished;
            }
        }
    }

    pub(super) fn reconcile(&mut self, snapshot: &Self) {
        for (sid, r) in &mut self.submissions {
            let Some(seen) = snapshot.submissions.get(sid) else {
                continue;
            };
            if matches!(r.phase, Phase::Unbound) && !matches!(seen.phase, Phase::Unbound) {
                r.branch.clone_from(&seen.branch);
            }
            if r.branch != seen.branch
                || seen
                    .phase
                    .input()
                    .is_some_and(|id| r.superseded.contains(id))
            {
                continue;
            }
            r.superseded.extend(seen.superseded.iter().cloned());
            match (&r.phase, &seen.phase) {
                (Phase::TurnEnded | Phase::Finished, _) | (_, Phase::Unbound) => {}
                (Phase::Queued(_, last), Phase::Queued(_, at)) if last < at => {
                    r.phase.clone_from(&seen.phase);
                }
                (_, Phase::Finished | Phase::TurnEnded | Phase::Consumed(..))
                | (Phase::Unbound, _)
                | (Phase::Queued(..), Phase::Released(..)) => {
                    r.phase.clone_from(&seen.phase);
                }
                _ => {}
            }
            r.progress(seen.progress_through);
        }
        self.prune();
    }

    fn replace_input(&mut self, previous: &str, next: &str) {
        if self.submitted.remove(previous) {
            self.submitted.insert(next.to_owned());
        }
    }

    pub(super) fn observe_submission(&mut self, branch: &str, event: &Event) {
        if matches!(event.content, EventContent::TurnEnd(_)) {
            self.retire_consumed(branch, event.sequence);
        }
        if let EventContent::InputDeleted(d) = &event.content {
            self.stop_progress(branch, event.sequence, Some(&d.input_id));
            if let Some(next) = &d.replaced_by {
                self.replace_input(&d.input_id, next);
                for r in self.submissions.values_mut() {
                    if r.branch == branch
                        && let Phase::Queued(id, _) = &r.phase
                        && *id == d.input_id
                    {
                        r.replace(next, event.sequence);
                    }
                }
            } else {
                self.submitted.remove(&d.input_id);
                for r in self.submissions.values_mut() {
                    if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                        r.phase = Phase::Finished;
                    }
                }
            }
        }
        if let EventContent::InputApplied(d) = &event.content {
            for r in self.submissions.values_mut() {
                if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                    r.phase.release(&d.input_id, event.sequence);
                }
            }
        }
        if let EventContent::InputConsumed(d) = &event.content {
            for r in self.submissions.values_mut() {
                if r.branch == branch && r.phase.input() == Some(&d.input_id) {
                    r.phase = Phase::Consumed(d.input_id.clone(), event.sequence);
                }
            }
        }
        if let EventContent::Input(d) = &event.content
            && let Some(sid) = &d.submission_id
            && let Some(r) = self.submissions.get_mut(sid)
            && matches!(r.phase, Phase::Unbound)
        {
            r.branch = branch.to_owned();
            r.phase = Phase::Queued(event.id.clone(), event.sequence);
            if r.owned
                || self
                    .writes
                    .values()
                    .any(|w| !w.keyed && w.sid == *sid && w.sent.get() == Some(&true))
            {
                self.submitted.insert(event.id.clone());
            }
        }
    }

    pub(super) fn event(&mut self, notice: &EventNotice) -> Result<(), Error> {
        self.observe_progress(notice);
        self.observe_submission(&notice.branch_id, &notice.event);
        if let EventContent::Input(d) = &notice.event.content
            && let Some(sid) = &d.submission_id
            && let Some(i) = self.pending.iter().position(|p| {
                matches!(&p.stage, Stage::Sending(sent, _) if sent.get() == Some(&true))
                    && p.sid == *sid
            })
        {
            let p = &mut self.pending[i];
            p.sent = true;

            self.bind(
                i,
                notice.branch_id.clone(),
                notice.event.id.clone(),
                Origin::Inserted,
            )?;
        }
        self.prune();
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
        let p = &mut self.pending[i];
        let mut id = id;
        if let Some(r) = self.submissions.get_mut(&p.sid) {
            if let Some(current) = r.phase.input() {
                id = current.to_owned();
            }
            if p.input.is_none() && matches!(r.stop, SubmissionStop::Unconfirmed { .. }) {
                r.stop = SubmissionStop::Wanted;
            }
        }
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
    fn finish(&mut self, i: usize, res: Result<String, Error>) -> Result<(), Error> {
        let p = self.pending.remove(i);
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

    fn warn_missed_cancel(&mut self, visible: &Projection) {
        let target = if let Some(turn) = &visible.turn {
            FailedStop::Turn(visible.branch.clone(), turn.clone())
        } else if let Some((sid, _)) = self
            .submissions
            .iter()
            .find(|(_, r)| r.branch == visible.branch && matches!(r.phase, Phase::Released(..)))
        {
            FailedStop::Submission(sid.clone())
        } else {
            return;
        };
        if !self.cancellation_warnings.contains(&target) {
            self.cancellation_warnings.push(target);
        }
    }

    pub(super) fn take_cancellation_warnings(&mut self, recovery_failed: bool) -> usize {
        let mut count =
            self.cancellation_warnings
                .drain(..)
                .filter(|failed| match failed {
                    FailedStop::Turn(branch, turn) => {
                        self.branches.get(branch).and_then(|b| b.turn.as_ref()) == Some(turn)
                    }
                    FailedStop::Submission(sid) => self.submissions.get(sid).is_some_and(|r| {
                        matches!(r.phase, Phase::Released(..) | Phase::Consumed(..))
                    }),
                })
                .count();
        if recovery_failed {
            for stop in &mut self.stops {
                if !stop.warned
                    && let Some((branch, turn)) = stop.turn()
                    && self.branches.get(branch).and_then(|b| b.turn.as_deref()) == Some(turn)
                {
                    stop.warned = true;
                    count += 1;
                }
            }
            for (sid, row) in &mut self.submissions {
                if !row.stop_warned
                    && matches!(row.stop, SubmissionStop::Wanted)
                    && matches!(row.phase, Phase::Released(..) | Phase::Consumed(..))
                    && !self.pending.iter().any(|p| p.sid == *sid)
                {
                    row.stop_warned = true;
                    count += 1;
                }
            }
        }
        count
    }

    pub(super) fn fail_switch(&mut self, error: Error) -> Result<(), Error> {
        for i in (0..self.pending.len()).rev() {
            let p = &self.pending[i];
            if matches!(p.stage, Stage::Changed) {
                let failure =
                    if p.cancelled || p.replies.iter().any(|r| r.cancellation().is_cancelled()) {
                        Error::request_cancelled()
                    } else {
                        error.clone()
                    };
                self.finish(i, Err(failure))?;
            }
        }
        self.fail_after_fork(error)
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
        self.writes.clear();
        for r in self.submissions.values_mut() {
            r.phase = Phase::Finished;
            r.stop = SubmissionStop::Idle { failed: false };
        }
        self.prune();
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
        for w in self.writes.values_mut() {
            w.timed_out = true;
            if w.sent.get() == Some(&true)
                && let Some(r) = self.submissions.get_mut(&w.sid)
                && matches!(r.stop, SubmissionStop::Idle { failed: false })
            {
                r.stop = SubmissionStop::Wanted;
            }
        }
        for i in (0..self.pending.len()).rev() {
            let p = &self.pending[i];
            if p.operation().is_some() || self.writes.contains_key(&p.token) {
                let error = submission_unknown(id, &p.sid);
                self.want_pending(i);
                self.finish(i, Err(error))?;
            }
        }
        Ok(())
    }
    pub(super) fn close(&mut self, projection: &Projection, archive: bool) {
        self.close_error = None;
        self.cancel_pending(archive);
        for r in self.submissions.values_mut() {
            if matches!(r.phase, Phase::Queued(..))
                || matches!(r.phase, Phase::Unbound)
                    && matches!(r.stop, SubmissionStop::Idle { failed: true })
            {
                r.request_stop();
            }
            if let SubmissionStop::Unconfirmed { retry_on_close } = &mut r.stop
                && !matches!(r.phase, Phase::Consumed(..))
            {
                *retry_on_close = true;
            }
        }
        self.stop_owned(projection, None);
    }

    fn stop_owned(&mut self, projection: &Projection, sid: Option<&str>) {
        if projection.turn.is_some() || self.activity.manual().is_none() {
            return;
        }
        for (key, r) in &mut self.submissions {
            if sid.is_none_or(|id| id == key)
                && r.branch == projection.branch
                && let Phase::Released(mid, _) = &r.phase
                && self.submitted.contains(mid)
                && matches!(r.stop, SubmissionStop::Idle { failed } if sid.is_none() || !failed)
            {
                r.stop = SubmissionStop::Wanted;
            }
        }
    }
    fn cancel_pending(&mut self, archive: bool) {
        for p in &mut self.pending {
            p.cancel();
        }
        for local in &self.commands {
            if archive {
                local.invalidate();
            } else {
                local.cancel();
            }
        }
    }
}

impl Session {
    pub(super) fn stopping_turns(&self) -> impl Iterator<Item = (&str, &str)> {
        self.v2.stops.iter().filter_map(Stop::turn)
    }

    fn active_turn(&self) -> Option<(&str, &str)> {
        let branch = self.v2.selected_branch().unwrap_or(&self.projection.branch);
        Some((branch, self.v2.branches.get(branch)?.turn.as_deref()?))
    }

    pub(super) fn cancelling_turn(&self) -> Option<(&str, &str)> {
        let active = self.active_turn()?;
        self.stopping_turns().find(|target| *target == active)
    }

    pub(super) fn cancel_v2(&mut self, archive: bool) {
        let v = &mut self.v2;
        v.cancel_pending(archive);
        let visible = &self.projection.branch;
        let branch = v.selected.as_ref().map_or(visible, |(_, id)| id);
        let progress = v.branches.get(branch);
        let include_released = progress.is_none_or(|b| b.turn.is_none() || b.turn_unverified);
        let mut targeted = false;
        for (sid, r) in &mut v.submissions {
            if matches!(r.phase, Phase::Queued(..))
                || matches!(r.phase, Phase::Unbound)
                    && (r.uncertain
                        || v.writes
                            .values()
                            .any(|w| w.sid == *sid && w.sent.get() == Some(&true)))
                || include_released && r.branch == *branch && matches!(r.phase, Phase::Released(..))
            {
                r.request_stop();
                targeted |= r.branch == *branch;
            }
        }
        let target = if let Some(turn) = progress.and_then(|b| b.turn.as_ref()) {
            StopTarget::Turn(turn.clone())
        } else {
            if self.removal.is_some() {
                return;
            }
            let command = v
                .commands
                .front()
                .and_then(|local| local.sent_compaction(branch));
            if command.is_none() && progress.is_none_or(|b| b.compacting.is_empty()) {
                if !targeted && branch != visible {
                    v.warn_missed_cancel(&self.projection);
                }
                return;
            }
            StopTarget::Compaction {
                operation: progress.and_then(BranchProgress::manual),
                command,
            }
        };
        let waiting = v
            .pending
            .iter()
            .filter(|p| p.queued_on(branch))
            .map(|p| p.token)
            .collect();
        for stop in v.stops.iter_mut().filter(|s| s.branch == *branch) {
            use StopTarget::Compaction;
            if matches!(stop.stage, StopStage::Waiting(_))
                && (stop.target == target
                    || matches!(
                        (&stop.target, &target),
                        (Compaction { .. }, Compaction { .. })
                    ))
            {
                stop.target = target;
                stop.stage = StopStage::Waiting(waiting);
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
            warned: false,
            branch: branch.clone(),
            target,
            stage: StopStage::Waiting(waiting),
        });
    }
}

impl Session {
    pub(super) fn closed_v2(&mut self, id: &str) -> Result<Vec<v2::SessionUpdate>, Error> {
        let announced = !self.v2.tools.release().is_empty();
        let mut updates = Vec::new();
        updates.extend(self.stop_waiting_for_images());
        updates.extend(self.reconcile_v2(resume::Exit::Close));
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
        self.images.connection.cancel();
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
        if key.is_none() && s.v2.viewed().is_none() && s.v2.switching.is_none() {
            return reply.respond_with_error(conversation_changed(&id));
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
            s.v2.pending.push(Pending {
                token,
                sid: key
                    .as_ref()
                    .map_or_else(|| token.to_string(), |key| submission(&id, key, 0)),
                key,
                attempt: 0,
                blocks,
                goal,
                replies: vec![reply],
                done: done.clone(),
                cancelled: false,
                sent: false,
                recheck: false,
                branch: s.v2.viewed().map(str::to_owned),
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
        let Some(local) = s.v2.commands.front() else {
            return;
        };
        let token = local.token;
        if s.v2.viewed() != Some(&local.branch) || local.branch != s.projection.branch {
            local.invalidate();
        }
        let write = local.write.clone();
        let cancel = local.cancel.clone();
        let config = s.config.clone();
        let branch = local.branch.clone();
        let rpc = self.rpc.clone();
        match &local.kind {
            LocalKind::Slash { name, words } => {
                let server_compact = name == "compact"
                    && words.is_empty()
                    && s.config.methods.contains("session.context.compact");
                let (name, words) = (name.clone(), words.clone());
                self.spawn(async move {
                    let (result, through) = if server_compact {
                        #[cfg(feature = "testing")]
                        crate::lookup_gate::pause(&format!("compact:{id}")).await;
                        if !cancel.is_cancelled() && write.sent.set(true).is_ok() {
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
                                &rpc, &id, &branch, &config, &name, &words,
                                crate::commands::Execution { cancel: &cancel, write: &write }
                            ) => result,
                        };
                        (result, None)
                    };
                    #[cfg(feature = "testing")]
                    crate::lookup_gate::pause(&format!("slash-result:{id}")).await;
                    Work::PromptV2(id, Action::Command(token, result, through, None))
                });
            }
            LocalKind::Goal(control) => {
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
                        let at = write
                            .change(super::change_goal(
                                &rpc,
                                &id,
                                &branch,
                                control.action,
                                control.objective,
                            ))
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
            if v.switching.is_none() && !self.resumes.contains_key(&id) {
                v.branches.retain(|branch, progress| {
                    *branch == s.projection.branch
                        || progress.turn.is_some()
                        || progress.manual().is_some()
                });
            }
            v.prune();
            for i in (0..v.pending.len()).rev() {
                let (prior, rest) = v.pending.split_at_mut(i);
                let p = &mut rest[0];
                let cancelled = p.cancelled;
                match p.stage {
                    Stage::Changed => {
                        if cancelled {
                            v.finish(i, Err(Error::request_cancelled()))?;
                        } else if v.switching.is_none()
                            && s.config_delivery == resume::ConfigDelivery::Live
                        {
                            v.finish(i, Err(conversation_changed(&id)))?;
                        } else {
                            continue;
                        }
                        continue 'drive;
                    }
                    Stage::Queued | Stage::Prepared(_) => {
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
                            && v.submissions.get(&p.sid).is_some_and(|r| {
                                !p.input.as_ref().unwrap().unchecked || r.stop.blocking()
                            }) =>
                    {
                        v.want_pending(i);
                        continue;
                    }
                    Stage::Held if p.input.as_ref().unwrap().unchecked => {
                        if v.submissions
                            .get(&p.sid)
                            .is_some_and(|r| matches!(r.stop, SubmissionStop::InFlight { .. }))
                        {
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
                let sid = v.pending[i].sid.clone();
                let known = v
                    .submissions
                    .get(&sid)
                    .and_then(|r| r.phase.input())
                    .map(str::to_owned);
                v.pending[i].stage = Stage::Reading(op);
                let session = id.clone();
                self.spawn(async move {
                    let result = tokio::select! {
                        biased;
                        _ = done.cancelled() => Ok(Delivery::Aborted),
                        result = lookup(&rpc, &session, &sid) => result,
                    };
                    Work::PromptV2(session, Action::Delivered(token, known, result))
                });
                continue 'drive;
            }
            for i in 0..v.submissions.len() {
                if !matches!(v.submissions[i].stop, SubmissionStop::Wanted) {
                    continue;
                }
                let (sid, row) = v.submissions.get_index(i).unwrap();
                if v.writes
                    .values()
                    .any(|w| w.sid == *sid && w.keyed && !w.timed_out)
                    || v.pending.iter().any(|p| {
                        p.sid == *sid && matches!(p.stage, Stage::Reading(_) | Stage::Retry(_))
                    })
                    || matches!(row.phase, Phase::Released(..) | Phase::Consumed(..))
                        && v.submissions.iter().any(|(other_sid, other)| {
                            matches!(other.phase, Phase::Queued(..))
                                && other.branch == row.branch
                                && v.pending.iter().any(|p| {
                                    p.sid == *other_sid
                                        && p.cancelled
                                        && p.withdraw_failed.is_none()
                                })
                        })
                {
                    continue;
                }
                let pending_done = v
                    .pending
                    .iter()
                    .find(|p| {
                        p.sid == *sid
                            && p.input.is_some()
                            && matches!(p.stage, Stage::Held | Stage::Retry(_))
                    })
                    .map(|p| p.done.clone());
                let sid = sid.clone();
                let op = Uuid::new_v4();
                let done = CancellationToken::new();
                let known = v.submissions[i].phase.input().map(str::to_owned);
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
                    Work::PromptV2(session, Action::Delivered(op, known, result))
                });
                continue 'drive;
            }
            let settled = v.writes.values().all(|r| r.timed_out)
                && v.pending.iter().all(|p| p.operation().is_none());
            if settled
                && !v.submissions.values().any(|r| {
                    matches!(
                        r.stop,
                        SubmissionStop::Wanted | SubmissionStop::InFlight { .. }
                    )
                })
            {
                let mut retry = false;
                for r in v.submissions.values_mut() {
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
                    #[cfg(feature = "testing")]
                    if let Some(turn) = args["turnId"].as_str()
                        && crate::lookup_gate::pause(&format!("fail-stop-write:{turn}")).await
                    {
                        return Work::PromptV2(
                            session,
                            Action::Stopped(token, Err(rpc::unavailable())),
                        );
                    }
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
                && !(self.closing[&id].method == "session.archive"
                    && v.commands.front().is_some_and(Local::sent_change))
                && !v.stopping()
                && !v.stops.iter().any(|stop| {
                    matches!(stop.stage, StopStage::Sent(_))
                        && matches!(stop.target, StopTarget::Compaction { .. })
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
                || v.stopping()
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
            let mode = if matches!(v.pending[i].stage, Stage::Prepared(_))
                && let Some(branch) = &v.pending[i].branch
            {
                let Some(mode) = v.input_mode(branch, s.agent_id.as_deref()) else {
                    return Ok(());
                };
                mode
            } else {
                InputMode::Queue
            };
            let (prior, rest) = v.pending.split_at_mut(i);
            let p = &mut rest[0];
            if !matches!(p.stage, Stage::Queued | Stage::Prepared(_))
                || p.cancelled
                || p.key.is_some() && prior.iter().any(|q| q.key == p.key)
            {
                return Ok(());
            }
            let token = p.token;
            let sid = p.sid.clone();
            let check = p.key.is_some() || p.sent;
            let branch = p.branch.clone();
            let abort = CancellationToken::new();
            let sent = Arc::new(OnceLock::new());
            let stage =
                std::mem::replace(&mut p.stage, Stage::Sending(sent.clone(), abort.clone()));
            v.writes.insert(
                token,
                SentWrite {
                    sid: sid.clone(),
                    keyed: p.key.is_some(),
                    sent: sent.clone(),
                    timed_out: false,
                },
            );
            let known = v
                .submissions
                .entry(sid.clone())
                .or_insert_with(|| Submission::new(s.projection.branch.clone()))
                .phase
                .input()
                .map(str::to_owned);
            if let Stage::Prepared(user) = stage {
                self.spawn(async move {
                    let result = match branch {
                        Some(branch) => submit(&rpc, &id, &sid, &branch, user, mode, &sent).await,
                        None => Ok(Delivery::Changed),
                    };
                    Work::PromptV2(id, Action::Delivered(token, known, result))
                });
                return Ok(());
            }
            let config = s.config.clone();
            let blocks = p.blocks.clone();
            let goal = p.goal.clone();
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
                    if branch.is_none() {
                        return Ok(Delivery::Changed);
                    }
                    if abort.is_cancelled() {
                        return Ok(Delivery::Aborted);
                    }
                    if let Some(control) = goal {
                        return Ok(Delivery::Command(LocalKind::Goal(control)));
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

                    Ok(Delivery::Prepared(user))
                }
                .await;
                Work::PromptV2(id, Action::Delivered(token, known, result))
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
        let mut notice = |update| {
            if let Some(pending) = self.resumes.get_mut(&id) {
                return pending.update(update, None);
            }
            self.outbox.notify(
                &self.cx,
                "session/update",
                encode_native(v2::UpdateSessionNotification::new(id.clone(), update))?,
            )
        };

        let mut warn = |error: &Error, target: FailedStop| {
            if s.removal.is_some()
                || error
                    .data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "branch_ended")
            {
                return Ok(());
            }
            if v.switching.is_some() {
                v.cancellation_warnings.push(target);
                return Ok(());
            }
            notice(cancellation_warning())
        };

        match action {
            Action::Command(token, result, through, goal) => {
                if v.commands.front().is_none_or(|local| local.token != token) {
                    return Ok(());
                }
                let local = v.commands.pop_front().unwrap();
                if local.sent_change()
                    && !local.write.outcome_known()
                    && self
                        .closing
                        .get(&id)
                        .is_some_and(|close| close.method == "session.archive")
                {
                    v.close_error.get_or_insert_with(command_unknown);
                }
                let sent = local.sent_compaction(&local.branch).is_some();
                let mut output = None;
                let compact_cmd =
                    matches!(&local.kind, LocalKind::Slash { name, .. } if name == "compact");
                let reason = if !sent && local.cancel.is_cancelled() {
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
                                    _ => sent && v.command_cancelled(&local, s.removal.is_some()),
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
                if sent {
                    if let Some(end) = through {
                        v.observe_through(local.branch, end);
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
                    let p = &mut v.pending[i];
                    p.cancel();
                    if let Some(r) = v.submissions.get_mut(&p.sid)
                        && (p.key.is_some() || p.written())
                    {
                        r.request_stop();
                    }
                }
            }
            Action::Stopped(token, result) => {
                let connected = self.rpc.ready();
                if matches!(&result, Err(error) if !degradable(error) || !connected) {
                    return Ok(());
                }
                if let Some(i) = v
                    .stops
                    .iter()
                    .position(|stop| matches!(stop.stage, StopStage::Sent(id) if id == token))
                {
                    let stop = v.stops.remove(i);
                    if connected
                        && s.removal.is_none()
                        && let Some((branch, turn)) = stop.turn()
                    {
                        if let Err(error) = result {
                            if !stop.warned
                                && v.branches.get(branch).and_then(|b| b.turn.as_deref())
                                    == Some(turn)
                            {
                                warn(&error, FailedStop::Turn(branch.to_owned(), turn.to_owned()))?;
                            }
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
            Action::Delivered(op, known, mut result) => {
                let mut stopped_pending = None;
                if let Some((sid, r)) = v.submissions.iter_mut().find(|(_, r)| {
                    matches!(&r.stop, SubmissionStop::InFlight { op: stop, .. } if stop.id == op)
                }) {
                    if matches!(&result, Err(e) if !degradable(e) || !self.rpc.ready())
                        || matches!(result, Ok(Delivery::Aborted))
                    {
                        return Ok(());
                    }
                    stopped_pending = v.pending.iter().position(|p| {
                        p.sid == *sid
                            && p.input.is_some()
                            && matches!(p.stage, Stage::Held | Stage::Retry(_))
                    });
                    if let Ok(Delivery::Found(receipt)) = &result {
                        r.receipt(receipt, known.as_deref());
                    }
                    result = match result {
                        Ok(Delivery::Removed(_)) => {
                            r.phase = Phase::Finished;
                            r.stop = SubmissionStop::Idle { failed: false };
                            if let Ok(Delivery::Removed(Some(sequence))) = result {
                                let branch = r.branch.clone();
                                v.stop_progress(&branch, sequence, None);
                            }
                            result
                        }
                        _ if matches!(r.phase, Phase::Finished | Phase::TurnEnded) => {
                            r.stop = SubmissionStop::Idle { failed: false };
                            Ok(Delivery::Removed(None))
                        }
                        Ok(Delivery::Missing | Delivery::Found(_)) => {
                            let progressed = matches!(
                                r.stop,
                                SubmissionStop::InFlight { progress: true, .. }
                            );
                            r.stop = if !matches!(r.phase, Phase::Consumed(..)) && progressed {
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
                            if let Err(error) = &other
                                && !r.stop_warned
                                && matches!(r.phase, Phase::Released(..) | Phase::Consumed(..))
                                && !v.pending.iter().any(|p| p.sid == *sid)
                            {
                                warn(error, FailedStop::Submission(sid.clone()))?;
                            }
                            r.stop = SubmissionStop::Idle { failed: true };
                            Ok(other.unwrap_or_else(|e| Delivery::FailedWithdrawal(e, true)))
                        }
                    };
                }
                let pending = stopped_pending
                    .or_else(|| v.pending.iter().position(|p| p.operation() == Some(op)));
                let write = v.writes.remove(&op);
                let sid = write
                    .as_ref()
                    .map(|w| w.sid.clone())
                    .or_else(|| pending.map(|i| v.pending[i].sid.clone()));
                let Some(sid) = sid else {
                    return self.drive_v2(id);
                };
                if let Some(w) = &write
                    && w.sent.get() == Some(&true)
                {
                    let uncertain =
                        matches!(result, Ok(Delivery::Found(_) | Delivery::Missing) | Err(_));
                    if let Some(row) = v.submissions.get_mut(&sid) {
                        row.uncertain |= uncertain;
                        row.owned |= match &result {
                            Ok(Delivery::Submitted(r)) => r.inserted || !w.keyed,
                            _ => !w.keyed && uncertain,
                        };
                    }
                    if uncertain && w.keyed && s.removal.is_some() {
                        v.close_error = Some(match self.closing.get(&id).map(|c| c.method) {
                            Some("session.archive") => submission_unknown(&id, &sid),
                            _ => busy(),
                        });
                    }
                    if let Ok(Delivery::Submitted(r)) = &result
                        && r.inserted
                    {
                        for warning in &r.warnings {
                            notice(v2::SessionUpdate::Notice(
                                v2::Notice::new(
                                    v2::NoticeSeverity::Warning,
                                    "Message submitted with a warning",
                                )
                                .description(warning.message.clone()),
                            ))?;
                        }
                    }
                }
                let mut notify = |s: &mut Session, update| {
                    if let Some(pending) = self.resumes.get_mut(&id) {
                        return pending.update(update, None);
                    }
                    s.send_update(&self.cx, &self.outbox, &id, update)
                };
                let queried = matches!(result, Ok(Delivery::Found(_)))
                    .then_some(known)
                    .flatten();
                if let Ok(Delivery::Found(r) | Delivery::Submitted(r)) = &mut result {
                    if pending.is_some() && r.state == Some(Disposition::Queued) {
                        v.submissions
                            .entry(sid.clone())
                            .or_insert_with(|| Submission::new(r.branch_id.clone()));
                    }
                    if let Some(row) = v.submissions.get_mut(&sid) {
                        let previous = row.phase.input().map(str::to_owned);
                        row.receipt(r, queried.as_deref());
                        if let Some(mid) = row.phase.latest()
                            && mid != r.input()
                        {
                            if r.replaced_by.is_some() && !row.superseded.contains(r.input()) {
                                if let Some(i) = pending {
                                    v.pending[i].recheck = true;
                                } else if let Some(p) = v.pending.iter_mut().find(|p| p.sid == sid)
                                    && let Some(input) = p.input.as_mut()
                                {
                                    input.unchecked = true;
                                }
                            }
                            r.replaced_by = Some(mid.to_owned());
                            r.state = Some(Disposition::Queued);
                        }
                        if matches!(row.phase, Phase::Released(..) | Phase::Consumed(..)) {
                            r.state = Some(Disposition::Released);
                        }
                        if let Some(next) = r.replaced_by.as_deref() {
                            v.replace_input(&r.event.id, next);
                            if let Some(old) = previous {
                                v.replace_input(&old, next);
                            }
                        }
                    }
                    if r.inserted
                        || write.as_ref().is_some_and(|w| !w.keyed)
                        || pending.is_some_and(|i| v.pending[i].key.is_none() && v.pending[i].sent)
                    {
                        v.submitted.insert(r.input().to_owned());
                    }
                    if s.removal.is_some() {
                        v.stop_owned(&s.projection, Some(&sid));
                    }
                    if pending.is_none()
                        && let Some(next) = r.replaced_by.as_ref()
                        && let Some(i) = v
                            .pending
                            .iter()
                            .position(|p| p.sid == sid && p.input.is_some() && !p.holds(next))
                    {
                        let edit = (next.clone(), r.event.sequence);
                        v.observe(i, Notice::Deleted(Some(edit)))?;
                    }
                }
                let Some(i) = pending else {
                    return self.drive_v2(id);
                };
                let p = &mut v.pending[i];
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
                    Ok(Delivery::Prepared(user)) => p.stage = Stage::Prepared(user),
                    Ok(Delivery::Aborted) => p.stage = Stage::Queued,
                    Ok(Delivery::Changed) => {
                        let sync = p.branch.is_some();
                        p.sent = false;
                        p.stage = Stage::Changed;
                        if sync {
                            v.invalidate();
                            if v.switching.is_none() && s.removal.is_none() {
                                if s.config_delivery == resume::ConfigDelivery::Live {
                                    if let Some(idle) = s.stop_waiting_for_images() {
                                        notify(s, idle)?;
                                    }
                                    self.begin_switch(id.clone(), None);
                                } else {
                                    v.switch_pending = true;
                                }
                            }
                        }
                    }
                    Ok(Delivery::Command(_)) if !cancelled && p.branch.is_none() => {
                        p.stage = Stage::Changed;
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
                            branch: p.branch.take().unwrap(),
                            write: Arc::default(),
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
                        if !active && let Some(idle) = s.stop_waiting_for_images() {
                            notify(s, idle)?;
                        }
                        s.v2.commands.push_back(local);
                        let first = s.v2.commands.len() == 1;
                        if let Some(running) = s.waiting_v2(false) {
                            notify(s, running)?;
                        }
                        if let Some(update) = update {
                            notify(s, update)?;
                        }
                        s.v2.finish(i, Ok(mid))?;
                        if !active && let Some(update) = s.snapshot(None) {
                            notify(s, update)?;
                        }
                        if first {
                            self.start_command(id.clone());
                        }
                        return self.drive_v2(id);
                    }
                    Ok(Delivery::Removed(_)) if !cancelled => {
                        p.input.as_mut().unwrap().unchecked = true;
                        v.observe(i, Notice::Deleted(None))?;
                    }
                    Ok(Delivery::Removed(_)) => v.finish(i, Err(Error::request_cancelled()))?,
                    Ok(Delivery::Found(r) | Delivery::Submitted(r)) => {
                        let mid = r.input().to_owned();
                        match r.state {
                            Some(Disposition::Deleted)
                                if p.key.is_some()
                                    && (!p.sent && (!cancelled || p.input.is_none())
                                        || submitted && !cancelled && p.input.is_none()) =>
                            {
                                p.sent = false;
                                p.attempt += 1;
                                p.sid = submission(&id, p.key.as_ref().unwrap(), p.attempt);
                                p.input = None;
                                p.stage = Stage::Queued;
                            }
                            Some(Disposition::Deleted) => {
                                v.finish(i, Err(Error::request_cancelled()))?
                            }
                            Some(Disposition::Released) => {
                                if r.branch_id == s.projection.branch {
                                    let unseen =
                                        (p.sent || p.input.is_some()) && !v.seen.contains_key(&mid);
                                    if unseen
                                        && r.replaced_by.is_none()
                                        && !v.delivery.shown.messages.contains(&mid)
                                    {
                                        let blocks = std::mem::take(&mut p.blocks);
                                        if matches!(&r.event.content, EventContent::Input(input)
                                            if input.mode == Some(InputMode::Steer))
                                        {
                                            v.activity.inline.insert(mid.clone(), blocks);
                                        } else {
                                            let message =
                                                v2::UserMessage::new(mid.clone()).content(blocks);
                                            if self.declarations.fork_at_turn {
                                                v.activity.user_messages.insert(mid.clone());
                                            }
                                            notify(s, v2::SessionUpdate::UserMessage(message))?;
                                        }
                                    }
                                    s.v2.discard_compaction_stop(&r.branch_id, |operation| {
                                        unseen || r.event.sequence > operation.unwrap_or(received)
                                    });
                                }
                                s.v2.finish(i, Ok(mid))?;
                            }
                            _ => {
                                let origin = if r.replaced_by.is_some() {
                                    Origin::Replacement
                                } else if r.inserted {
                                    Origin::Inserted
                                } else {
                                    Origin::Existing
                                };
                                v.bind(i, r.branch_id, mid, origin)?
                            }
                        }
                    }
                    Ok(Delivery::Missing)
                        if p.input.is_none() && p.branch.is_none() && !cancelled && !p.sent =>
                    {
                        p.stage = Stage::Changed;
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
                            || v.submissions.get(&sid).is_none_or(|r| {
                                matches!(r.stop, SubmissionStop::Unconfirmed { .. })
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
                            _ => submission_unknown(&id, &p.sid),
                        };
                        if s.removal.is_some() {
                            v.close_error = Some(e.clone());
                        }
                        v.finish(i, Err(e))?;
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
